use std::{
    cell::RefCell,
    time::Duration,
};

use futures::future::BoxFuture;
use rinit_service::{
    graph::Node,
    service_state::{
        IdleServiceState,
        ServiceState,
        TransitioningServiceState,
    },
    types::Service,
};
use tokio::{
    sync::{
        oneshot,
        watch,
    },
    time::timeout,
};

pub struct LiveService {
    pub node: Node,
    // watch keeps the latest state and wakes every waiter on change; unlike
    // a broadcast channel there is no lag error to mis-handle. send_replace
    // works with no subscribed receiver, so no receiver is kept around.
    state: watch::Sender<ServiceState>,
    pub stop_tx: RefCell<Option<oneshot::Sender<()>>>,
    pub remove: bool,
    pub new: Option<Box<LiveService>>,
}

impl LiveService {
    pub fn new(node: Node) -> Self {
        let (state, _) = watch::channel(ServiceState::Idle(IdleServiceState::Down));
        Self {
            node,
            state,
            stop_tx: RefCell::new(None),
            remove: false,
            new: None,
        }
    }

    pub fn state(&self) -> ServiceState {
        *self.state.borrow()
    }

    pub fn update_state(
        &self,
        new: ServiceState,
    ) {
        self.state.send_replace(new);
    }

    pub fn get_timeout(&self) -> Duration {
        Duration::from_millis(match self.state() {
            ServiceState::Idle(_) => 0,
            ServiceState::Transitioning(state) => {
                match state {
                    TransitioningServiceState::Starting => {
                        match &self.node.service {
                            Service::Bundle(_) | Service::Virtual(_) => 0,
                            Service::Longrun(longrun) => {
                                longrun.run.timeout as u64 * longrun.run.max_deaths as u64
                            }
                            Service::Oneshot(oneshot) => oneshot.start.get_maximum_time(),
                        }
                    }
                    TransitioningServiceState::Stopping => {
                        match &self.node.service {
                            Service::Bundle(_) | Service::Virtual(_) => 0,
                            Service::Longrun(longrun) => {
                                longrun.run.timeout_kill as u64
                                    + if let Some(finish) = &longrun.finish {
                                        finish.get_maximum_time()
                                    } else {
                                        0
                                    }
                            }
                            Service::Oneshot(oneshot) => {
                                if let Some(stop) = &oneshot.stop {
                                    stop.get_maximum_time()
                                } else {
                                    0
                                }
                            }
                        }
                    }
                }
            }
        })
    }

    /// Wait until the service settles in an idle (non-transitioning) state.
    /// A BoxFuture is returned so that it's independent from the live_service
    pub fn wait_idle_state(&self) -> BoxFuture<'static, IdleServiceState> {
        let mut rx = self.state.subscribe();
        let wait_timeout = self.get_timeout();
        Box::pin(async move {
            match timeout(
                wait_timeout,
                rx.wait_for(|state| matches!(state, ServiceState::Idle(_))),
            )
            .await
            {
                Ok(Ok(state)) => {
                    match *state {
                        ServiceState::Idle(idle) => idle,
                        ServiceState::Transitioning(_) => unreachable!(),
                    }
                }
                // The sender was dropped or the wait timed out
                _ => IdleServiceState::Down,
            }
        })
    }
}
