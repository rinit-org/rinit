use nix::unistd::Uid;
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

use crate::live_service_graph::LiveServiceGraph;

type ConnectionError = ConnectionErrorGeneric<Result<Reply, RequestError>>;

#[derive(Debug, Clone, Copy)]
pub enum ShutdownKind {
    Reboot,
    Poweroff,
    SoftReboot,
}

pub struct RequestHandler {
    graph: RwLock<LiveServiceGraph>,
    // Serializes the requests that hold a `graph` guard across a long chain
    // of awaits — Start/Stop/RestartService, Start/StopAllServices, and
    // ReloadGraph — against each other.
    //
    // tokio's RwLock is write-preferring: once a writer is queued, every
    // subsequent read (even a fresh, otherwise-independent one) blocks
    // behind it, regardless of readers already holding the lock. A
    // Start/StopAllServices holds a read guard for its whole duration,
    // which includes waiting on ServiceIsUp callbacks that themselves need
    // a *fresh* read to report progress. If a ReloadGraph queued a writer
    // in the meantime, those callbacks would queue behind it too — but the
    // writer can't be granted until the orchestrating read guard is
    // dropped, which won't happen until those very callbacks get through.
    // That's a priority inversion, not a deadlock (each stuck callback
    // eventually resolves via its own wait_idle_state timeout), but it
    // means every service being started/stopped concurrently degrades to
    // its full timeout instead of actually completing promptly.
    //
    // Holding this before ever attempting `graph.write()`/`graph.read()`
    // for one of those requests means a ReloadGraph can never queue a
    // writer while one of the others is in flight in the first place —
    // ServiceIsUp/ServicesStatus/ServiceStatus deliberately never take
    // this, since they must stay reachable while an operation is waiting
    // on them.
    ops: tokio::sync::Mutex<()>,
    shutdown_tx: std::sync::Mutex<Option<oneshot::Sender<ShutdownKind>>>,
}

impl RequestHandler {
    pub fn new(
        graph: LiveServiceGraph,
        shutdown_tx: oneshot::Sender<ShutdownKind>,
    ) -> Self {
        Self {
            graph: RwLock::new(graph),
            ops: tokio::sync::Mutex::new(()),
            shutdown_tx: std::sync::Mutex::new(Some(shutdown_tx)),
        }
    }

    pub async fn handle_stream(
        &self,
        stream: UnixStream,
        shutdown: bool,
    ) -> Result<(), ConnectionError> {
        if !Self::is_authorized(&stream) {
            warn!("rejected connection from an unauthorized peer");
            return Ok(());
        }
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

    pub async fn handle_request(
        &self,
        request: Request,
    ) -> Result<Reply, RequestError> {
        Ok(match request {
            Request::ServiceIsUp(name, up) => {
                let graph = self.graph.read().await;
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
                // Down transition.
                let needs_update = new_state == IdleServiceState::Down
                    && {
                        let live_service = graph.get_service(&name)?;
                        live_service.remove || live_service.new.is_some()
                    };
                if needs_update {
                    drop(graph);
                    // try_write, not write: this must never block. A
                    // Start/StopAllServices holds a read guard on this same
                    // RwLock for its entire duration, which includes
                    // waiting on exactly this callback to come back over
                    // IPC — an unconditional write() here would queue
                    // behind that read guard (or behind an `ops`-holding
                    // ReloadGraph in the process of upgrading, see `ops`)
                    // and never resolve. On contention, just skip: the same
                    // condition (state == Down && (remove || new.is_some()))
                    // is swept by apply_pending_updates after every
                    // mutating request, so nothing is lost, only deferred.
                    if let Ok(mut graph) = self.graph.try_write() {
                        graph.update_service(&name)?;
                    }
                }
                Reply::Empty
            }
            Request::ServicesStatus => {
                let graph = self.graph.read().await;
                Reply::ServicesStates(Self::services_states(&graph))
            }
            Request::ServiceStatus(service) => {
                let graph = self.graph.read().await;
                let state = graph.get_service(&service)?.wait_idle_state();
                drop(graph);
                Reply::ServiceState(service.clone(), ServiceState::Idle(state.await))
            }
            Request::StartService { service, runlevel } => {
                let _ops = self.ops.lock().await;
                let graph = self.graph.read().await;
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
                let _ops = self.ops.lock().await;
                let graph = self.graph.read().await;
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
                let _ops = self.ops.lock().await;
                let graph = self.graph.read().await;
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
                let _ops = self.ops.lock().await;
                let graph = self.graph.read().await;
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
                let _ops = self.ops.lock().await;
                let graph = self.graph.read().await;
                graph.stop_all_services(runlevel).await;
                drop(graph);
                self.apply_pending_updates().await;
                Reply::Empty
            }
            Request::ReloadGraph => {
                let _ops = self.ops.lock().await;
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

    /// Snapshot the name and state of every live service.
    fn services_states(graph: &LiveServiceGraph) -> Vec<(String, ServiceState)> {
        graph
            .live_services
            .iter()
            .map(|(name, live_service)| (name.clone(), live_service.state()))
            .collect()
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
                live_service.state() == ServiceState::Idle(IdleServiceState::Down)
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

    /// Only the socket owner's uid or root may issue requests.
    ///
    /// This is defense in depth on top of the restrictive permissions the
    /// socket's directory is created with: Linux does not reliably enforce
    /// a Unix socket's own mode bits for connect(2), so an unexpectedly
    /// permissive directory (a misconfigured deployment, a stale socket
    /// left over from a different setup, ...) must not translate into
    /// arbitrary local users controlling rinit.
    fn is_authorized(stream: &UnixStream) -> bool {
        match stream.peer_cred() {
            Ok(cred) => cred.uid() == 0 || cred.uid() == Uid::current().as_raw(),
            Err(err) => {
                warn!("unable to get peer credentials, rejecting connection: {err}");
                false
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

    pub async fn handle_request_shutdown(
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
            Request::ServicesStatus => Reply::ServicesStates(Self::services_states(&graph)),
            _ => {
                return Err(RequestError::SystemError {
                    err: "request not available during shutdown".to_string(),
                });
            }
        })
    }
}

#[cfg(test)]
mod test {
    use std::{
        rc::Rc,
        time::Duration,
    };

    use rinit_service::dirs::Dirs;
    use tokio::sync::oneshot;

    use super::*;
    use crate::live_service_graph::LiveServiceGraph;

    /// tokio's RwLock is write-preferring, so a ReloadGraph that queued a
    /// writer against `graph` while a Start/StopAllServices-style operation
    /// held a read guard for its whole duration would block every
    /// subsequent read — including the ServiceIsUp callbacks that very
    /// operation depends on to make progress. `ops` fixes this by making
    /// ReloadGraph wait for that operation to finish *before* it ever
    /// attempts `graph.write()`, so no writer is ever queued while one is
    /// in flight. This holds `ops` directly (standing in for whichever real
    /// operation would hold it) and asserts a concurrent ServiceIsUp still
    /// gets through promptly while a ReloadGraph is stuck waiting on it.
    #[tokio::test]
    async fn reload_graph_pending_does_not_block_service_is_up() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let graph = LiveServiceGraph::new(Dirs::default()).unwrap();
                let (shutdown_tx, _shutdown_rx) = oneshot::channel();
                let handler = Rc::new(RequestHandler::new(graph, shutdown_tx));

                // Simulate a real in-flight operation: it holds `ops` AND a
                // `graph` read guard for its whole duration (exactly what
                // Start/StopAllServices/Start/Stop/RestartService do).
                let ops_guard = handler.ops.lock().await;
                let graph_guard = handler.graph.read().await;

                let handler_clone = handler.clone();
                let reload_task = tokio::task::spawn_local(async move {
                    handler_clone.handle_request(Request::ReloadGraph).await
                });

                // Give the spawned task a moment to actually start waiting,
                // rather than just not having run yet.
                tokio::time::sleep(Duration::from_millis(50)).await;

                let result = tokio::time::timeout(
                    Duration::from_secs(2),
                    handler.handle_request(Request::ServiceIsUp("nonexistent".to_string(), true)),
                )
                .await;
                assert!(
                    result.is_ok(),
                    "ServiceIsUp must not block behind a ReloadGraph that's queued on `ops`"
                );

                drop(graph_guard);
                drop(ops_guard);
                reload_task.await.unwrap().ok();
            })
            .await;
    }
}
