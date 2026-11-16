use std::{
    cell::{
        Cell,
        RefCell,
    },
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
    // Guards the *actual* stop procedure (running a stop script, sending
    // stop_tx, ...) against being dispatched twice concurrently. This is
    // deliberately independent of `state`: stop_all_services marks every
    // service it's about to stop as Transitioning::Stopping up front (for
    // ordering, see stop_all_services), which happens *before*
    // stop_service_impl ever runs for most of them — checking `state` alone
    // there would see that pre-mark and treat the service as already
    // handled, when the real stop procedure hasn't run at all yet.
    stop_dispatched: Cell<bool>,
}

impl LiveService {
    /// Ceiling used for a Virtual service's Starting/Stopping timeout (see
    /// `get_timeout`): with no graph access to look up the actual
    /// provider's own timeout, this is a generous fixed safety net, not a
    /// precise bound.
    const VIRTUAL_TRANSITION_CEILING_MS: u64 = 30_000;

    pub fn new(node: Node) -> Self {
        let (state, _) = watch::channel(ServiceState::Idle(IdleServiceState::Down));
        Self {
            node,
            state,
            stop_tx: RefCell::new(None),
            remove: false,
            new: None,
            stop_dispatched: Cell::new(false),
        }
    }

    pub fn state(&self) -> ServiceState {
        *self.state.borrow()
    }

    pub fn update_state(
        &self,
        new: ServiceState,
    ) {
        if new == ServiceState::Idle(IdleServiceState::Down) {
            // The service is fully down and, if started again, will need a
            // fresh stop cycle later: make the guard available again.
            self.stop_dispatched.set(false);
        }
        self.state.send_replace(new);
    }

    /// Try to become the one caller that actually runs the stop procedure
    /// for this service. Returns `true` the first time it's called since
    /// the service last went down (or was created); every concurrent or
    /// subsequent call before that returns `false`.
    pub fn dispatch_stop(&self) -> bool {
        !self.stop_dispatched.replace(true)
    }

    pub fn get_timeout(&self) -> Duration {
        Duration::from_millis(match self.state() {
            ServiceState::Idle(_) => 0,
            ServiceState::Transitioning(state) => {
                match state {
                    TransitioningServiceState::Starting => {
                        match &self.node.service {
                            Service::Bundle(_) => 0,
                            // Unlike Bundle, a Virtual service's Starting
                            // transition isn't instantaneous: it delegates
                            // to a real provider's own start_service call,
                            // which can take as long as that provider's own
                            // startup. LiveService has no access to the
                            // rest of the graph to look up the actual
                            // provider's timeout, so this is a generous
                            // fixed ceiling rather than a precise bound —
                            // it only matters as a safety net against a
                            // truly stuck provider; a normal start still
                            // resolves the underlying watch well before it.
                            Service::Virtual(_) => Self::VIRTUAL_TRANSITION_CEILING_MS,
                            Service::Longrun(longrun) => {
                                // max_deaths == 0 means "don't retry", not
                                // "don't even wait for the one attempt that
                                // is still made" — multiplying by it
                                // directly would collapse the wait to zero
                                // and fail every such service instantly.
                                // A notify-enabled longrun can wait up to
                                // its own `notify` seconds per attempt,
                                // separately from (and often longer than)
                                // the plain millisecond `timeout`.
                                let script_timeout =
                                    Duration::from_millis(longrun.run.timeout as u64);
                                let per_attempt =
                                    crate::supervision::notify_timeout(&longrun.run, script_timeout);
                                per_attempt.as_millis() as u64
                                    * longrun.run.max_deaths.max(1) as u64
                            }
                            Service::Oneshot(oneshot) => oneshot.start.get_maximum_time(),
                        }
                    }
                    TransitioningServiceState::Stopping => {
                        match &self.node.service {
                            Service::Bundle(_) => 0,
                            // Same reasoning as the Starting arm above: a
                            // Virtual service's Stopping transition can wait
                            // on a real provider's own stop procedure.
                            Service::Virtual(_) => Self::VIRTUAL_TRANSITION_CEILING_MS,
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

#[cfg(test)]
mod test {
    use rinit_service::types::{
        Longrun,
        Script,
        ScriptEnvironment,
        ScriptPrefix,
        ServiceOptions,
    };

    use super::*;

    fn make_longrun_live(
        timeout_ms: u32,
        max_deaths: u8,
        notify: Option<u8>,
    ) -> LiveService {
        let mut script = Script::new(ScriptPrefix::Bash, "true".to_string());
        script.timeout = timeout_ms;
        script.max_deaths = max_deaths;
        script.notify = notify;
        let live = LiveService::new(Node::new(Service::Longrun(Longrun {
            name: "test".to_string(),
            run: script,
            finish: None,
            options: ServiceOptions::new(),
            environment: ScriptEnvironment::new(),
            sockets: Vec::new(),
        })));
        live.update_state(ServiceState::Transitioning(
            TransitioningServiceState::Starting,
        ));
        live
    }

    #[test]
    fn get_timeout_waits_at_least_one_attempt_even_with_max_deaths_zero() {
        // max_deaths == 0 means "don't retry", not "the one attempt still
        // made gets no time at all" — the old `timeout * max_deaths`
        // formula collapsed to zero here.
        let live = make_longrun_live(3000, 0, None);
        assert_eq!(live.get_timeout(), Duration::from_millis(3000));
    }

    #[test]
    fn get_timeout_accounts_for_notify_seconds_not_just_millisecond_timeout() {
        // A notify-enabled longrun can wait up to `notify` seconds per
        // attempt internally; get_timeout used to ignore that and use only
        // the (often much shorter) millisecond `timeout`.
        let live = make_longrun_live(3000, 3, Some(30));
        assert_eq!(live.get_timeout(), Duration::from_millis(30_000 * 3));
    }

    #[test]
    fn stop_dispatch_is_one_shot_until_the_service_goes_down_again() {
        let live = make_longrun_live(3000, 3, None);
        assert!(live.dispatch_stop(), "first dispatch should claim the stop");
        assert!(
            !live.dispatch_stop(),
            "a concurrent second dispatch must not also run the stop procedure"
        );
        live.update_state(ServiceState::Idle(IdleServiceState::Down));
        assert!(
            live.dispatch_stop(),
            "once fully down (e.g. after a restart) the guard must be available again"
        );
    }
}
