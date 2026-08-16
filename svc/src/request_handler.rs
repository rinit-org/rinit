use futures::{
    prelude::*,
    stream::StreamExt,
};
use remoc::rch;
use rinit_ipc::{
    request_error::RequestError,
    ConnectionError as ConnectionErrorGeneric,
    Reply,
    Request,
};
use rinit_service::service_state::{
    IdleServiceState,
    ServiceState,
};
use tokio::{
    net::UnixStream,
    sync::{
        oneshot,
        RwLock,
    },
    task,
};
use tracing::{
    error,
    info,
    warn,
};

use crate::{
    live_service::LiveService,
    live_service_graph::{
        LiveGraphError,
        LiveServiceGraph,
    },
};

type ConnectionError = ConnectionErrorGeneric<Result<Reply, RequestError>>;

#[derive(Debug, Clone, Copy)]
pub enum ShutdownKind {
    Reboot,
    Poweroff,
    SoftReboot,
}

pub struct RequestHandler {
    graph: RwLock<LiveServiceGraph>,
    shutdown_tx: std::sync::Mutex<Option<oneshot::Sender<ShutdownKind>>>,
}

impl RequestHandler {
    pub fn new(
        graph: LiveServiceGraph,
        shutdown_tx: oneshot::Sender<ShutdownKind>,
    ) -> Self {
        Self {
            graph: RwLock::new(graph),
            shutdown_tx: std::sync::Mutex::new(Some(shutdown_tx)),
        }
    }

    pub async fn handle_stream(
        &self,
        stream: UnixStream,
        shutdown: bool,
    ) -> Result<(), ConnectionError> {
        let (socket_rx, socket_tx) = stream.into_split();
        let (conn, mut tx, mut rx): (
            _,
            rch::base::Sender<Result<Reply, RequestError>>,
            rch::base::Receiver<Request>,
        ) = remoc::Connect::io(remoc::Cfg::default(), socket_rx, socket_tx).await?;
        // This has to be spawned in a different task, otherwise everything blocks
        task::spawn_local(conn);
        loop {
            let request = match rx.recv().await {
                Ok(val) => {
                    match val {
                        Some(req) => req,
                        // No new requests
                        None => break,
                    }
                }
                Err(err) => {
                    match err {
                        // The connection terminated, break out of the loop
                        rch::base::RecvError::Receive(err) if err.is_terminated() => break,
                        rch::base::RecvError::Receive(_)
                        | rch::base::RecvError::Deserialize(_)
                        | rch::base::RecvError::MissingPorts(_) => {
                            return Err(ConnectionError::ReceiveError { source: err });
                        }
                    }
                }
            };
            let reply = if shutdown {
                self.handle_request_shutdown(request).await
            } else {
                self.handle_request(request).await
            };
            tx.send(reply).await?;
        }

        Ok(())
    }

    pub async fn handle_request<'a>(
        &self,
        request: Request,
    ) -> Result<Reply, RequestError> {
        let graph = self.graph.read().await;
        Ok(match request {
            Request::ServiceIsUp(name, up) => {
                let new_state = if up {
                    info!("Service {name} is up");
                    IdleServiceState::Up
                } else {
                    info!("Service {name} is down");
                    IdleServiceState::Down
                };
                graph.update_service_state(&name, new_state)?;
                // update_service only has work to do (and so only needs a write
                // lock) when a graph reload left this service marked for
                // removal or replacement; that's the rare case, not every
                // Down transition. Requesting a write lock unconditionally
                // here would deadlock: StartAllServices/StopAllServices hold
                // a read lock on this same RwLock for their entire duration,
                // which includes waiting on exactly these ServiceIsUp(Down)
                // callbacks to come back over IPC.
                let needs_update = new_state == IdleServiceState::Down
                    && {
                        let live_service = graph.get_service(&name)?;
                        live_service.remove || live_service.new.is_some()
                    };
                if needs_update {
                    drop(graph);
                    let mut graph = self.graph.write().await;
                    graph.update_service(&name)?;
                }
                Reply::Empty
            }
            Request::ServicesStatus() => {
                let services: Vec<Result<&LiveService, LiveGraphError>> = graph
                    .live_services
                    .iter()
                    .map(|(_, live_service)| live_service)
                    .map(Result::Ok)
                    .collect();
                let states = stream::iter(services)
                    .then(move |res| async move {
                        match res {
                            Ok(live_service) => {
                                Ok((
                                    live_service.node.name().to_owned(),
                                    *live_service.state.borrow(),
                                ))
                            }
                            Err(err) => Err(err),
                        }
                    })
                    .collect::<Vec<_>>()
                    .await;
                Reply::ServicesStates(states.into_iter().collect::<Result<Vec<_>, _>>()?)
            }
            Request::ServiceStatus(service) => {
                let state = graph.get_service(&service)?.wait_idle_state();
                drop(graph);
                Reply::ServiceState(service.clone(), ServiceState::Idle(state.await))
            }
            Request::StartService { service, runlevel } => {
                graph.check_runlevel(&service, runlevel)?;
                let live_service = graph.get_service(&service)?;
                graph.start_service(live_service).await?;
                let state = graph.get_service(&service)?.wait_idle_state();
                drop(graph);
                let up = state.await == IdleServiceState::Up;
                self.apply_pending_updates().await;
                Reply::Success(up)
            }
            Request::StopService { service, runlevel } => {
                graph.check_runlevel(&service, runlevel)?;
                let live_service = graph.get_service(&service)?;
                graph.stop_service(live_service).await?;
                let state = graph.get_service(&service)?.wait_idle_state();
                drop(graph);
                let down = state.await == IdleServiceState::Down;
                self.apply_pending_updates().await;
                Reply::Success(down)
            }
            Request::RestartService { service, runlevel } => {
                graph.check_runlevel(&service, runlevel)?;
                let live_service = graph.get_service(&service)?;
                graph.stop_service(live_service).await?;
                // Wait for the service to be fully down before restarting
                let down = graph.get_service(&service)?.wait_idle_state();
                drop(graph);
                down.await;
                // A restart is exactly when a pending replacement from a
                // graph reload should take effect
                self.apply_pending_updates().await;
                let graph = self.graph.read().await;
                let live_service = graph.get_service(&service)?;
                graph.start_service(live_service).await?;
                let state = graph.get_service(&service)?.wait_idle_state();
                drop(graph);
                Reply::Success(state.await == IdleServiceState::Up)
            }
            Request::StartAllServices(runlevel) => {
                // Startup failures don't fail the request as a whole, but
                // they must not vanish either
                for res in graph.start_all_services(runlevel).await {
                    if let Err(err) = res {
                        error!("{err}");
                    }
                }
                drop(graph);
                self.apply_pending_updates().await;
                Reply::Empty
            }
            Request::StopAllServices(runlevel) => {
                graph.stop_all_services(runlevel).await;
                drop(graph);
                self.apply_pending_updates().await;
                Reply::Empty
            }
            Request::ReloadGraph => {
                drop(graph);
                let mut graph = self.graph.write().await;
                graph.reload_dependency_graph().await?;
                Reply::Empty
            }
            Request::Reboot => {
                self.trigger_shutdown(ShutdownKind::Reboot);
                Reply::Empty
            }
            Request::Poweroff => {
                self.trigger_shutdown(ShutdownKind::Poweroff);
                Reply::Empty
            }
            Request::SoftReboot => {
                self.trigger_shutdown(ShutdownKind::SoftReboot);
                Reply::Empty
            }
        })
    }

    /// Apply removals/replacements recorded by a graph reload to services
    /// that have since reached the Down state.
    ///
    /// Longruns trigger this bookkeeping through their ServiceIsUp message;
    /// oneshots, bundles and virtual services update their state in-process
    /// without going through IPC, so this sweep runs after every request
    /// that may have brought services down.
    async fn apply_pending_updates(&self) {
        let graph = self.graph.read().await;
        let marked: Vec<String> = graph
            .live_services
            .iter()
            .filter(|(_, live_service)| {
                *live_service.state.borrow() == ServiceState::Idle(IdleServiceState::Down)
                    && (live_service.remove || live_service.new.is_some())
            })
            .map(|(name, _)| name.clone())
            .collect();
        drop(graph);
        if marked.is_empty() {
            return;
        }
        let mut graph = self.graph.write().await;
        for name in marked {
            if let Err(err) = graph.update_service(&name) {
                warn!("unable to update service {name}: {err}");
            }
        }
    }

    fn trigger_shutdown(
        &self,
        kind: ShutdownKind,
    ) {
        if let Ok(mut guard) = self.shutdown_tx.lock() {
            if let Some(tx) = guard.take() {
                tx.send(kind).ok();
            }
        }
    }

    pub async fn handle_request_shutdown<'a>(
        &self,
        request: Request,
    ) -> Result<Reply, RequestError> {
        let graph = self.graph.read().await;
        Ok(match request {
            Request::ServiceIsUp(name, up) => {
                let new_state = if up {
                    info!("Service {name} is up");
                    IdleServiceState::Up
                } else {
                    info!("Service {name} is down");
                    IdleServiceState::Down
                };
                graph.update_service_state(&name, new_state)?;
                Reply::Empty
            }
            Request::ServicesStatus() => {
                let services: Vec<Result<&LiveService, LiveGraphError>> = graph
                    .live_services
                    .iter()
                    .map(|(_, live_service)| live_service)
                    .map(Result::Ok)
                    .collect();
                let states = stream::iter(services)
                    .then(move |res| async move {
                        match res {
                            Ok(live_service) => {
                                Ok((
                                    live_service.node.name().to_owned(),
                                    *live_service.state.borrow(),
                                ))
                            }
                            Err(err) => Err(err),
                        }
                    })
                    .collect::<Vec<_>>()
                    .await;
                Reply::ServicesStates(states.into_iter().collect::<Result<Vec<_>, _>>()?)
            }
            _ => {
                return Err(RequestError::SystemError {
                    err: "request not available during shutdown".to_string(),
                });
            }
        })
    }
}
