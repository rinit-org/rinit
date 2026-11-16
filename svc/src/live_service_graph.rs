use std::{
    self,
    collections::HashMap,
};

use async_recursion::async_recursion;
use async_scoped_local::TokioScope;
use futures::future;
use indexmap::IndexMap;
use tokio::sync::oneshot;
use rinit_ipc::request_error::{
    DependencyFailedToStartSnafu,
    DependencyGraphNotFoundSnafu,
    DependentsStillRunningSnafu,
    LogicError,
    RequestError,
    RequiresOneFailedToStartSnafu,
    RunLevelMustMatchSnafu,
    ServiceFailedToStartSnafu,
    ServiceNotFoundSnafu,
};
use rinit_service::{
    dirs::Dirs,
    graph::DependencyGraph,
    service_state::{
        IdleServiceState,
        ServiceState,
        TransitioningServiceState,
    },
    types::{
        RunLevel,
        Service,
    },
};
use snafu::{
    ensure,
    OptionExt,
    ResultExt,
    Snafu,
};
use tokio::task;
use tokio_stream::StreamExt;
use tracing::{
    error,
    info,
    trace,
    warn,
};

use crate::{
    live_service::LiveService,
    supervision::{
        run_short_lived_script,
        signal_wait_fun,
        supervise_long_lived_process,
    },
};

pub struct LiveServiceGraph {
    pub live_services: IndexMap<String, LiveService>,
    config: Dirs,
}

#[derive(Snafu, Debug)]
pub enum SystemError {
    #[snafu(display("error loading dependency graph from disk: {source}"))]
    LoadGraphError {
        source: rinit_service::graph::GraphFileError,
    },
    #[snafu(display("error when joining tasks: {source}"))]
    JoinError { source: tokio::task::JoinError },
}

// Snafu doesn't work with enums of enums
// https://github.com/shepmaster/snafu/issues/199
// Use structs as workaround
#[derive(Snafu, Debug)]
pub enum LiveGraphError {
    #[snafu(display("{err}"))]
    SystemError { err: SystemError },
    #[snafu(display("{err}"))]
    LogicError { err: LogicError },
}

impl From<LogicError> for LiveGraphError {
    fn from(e: LogicError) -> Self {
        LiveGraphError::LogicError { err: e }
    }
}

impl From<SystemError> for LiveGraphError {
    fn from(e: SystemError) -> Self {
        LiveGraphError::SystemError { err: e }
    }
}

impl From<LiveGraphError> for RequestError {
    fn from(e: LiveGraphError) -> Self {
        match e {
            LiveGraphError::SystemError { err } => {
                RequestError::SystemError {
                    err: format!("{err}"),
                }
            }
            LiveGraphError::LogicError { err } => RequestError::LogicError { err },
        }
    }
}

type Result<T> = std::result::Result<T, LiveGraphError>;

impl LiveServiceGraph {
    pub fn new(config: Dirs) -> Result<Self> {
        let mut graph = DependencyGraph::load(&config.graph_filename())
            .with_context(|_| LoadGraphSnafu)?;
        Self::add_fstab_mounts(&mut graph);
        Ok(Self {
            live_services: graph
                .nodes
                .into_iter()
                .map(|(name, node)| (name, LiveService::new(node)))
                .collect(),
            config,
        })
    }

    /// Regenerate `/etc/fstab`-derived mount services and merge them into
    /// `graph` in memory only (never persisted back to disk via
    /// `graph.save`), so they're fresh on every start and disappear on
    /// their own if `/etc/fstab` changes — generator semantics, not
    /// enable/disable state. System mode only: fstab is a system-wide
    /// concept, and mounting is a graceful no-op-on-failure operation
    /// (`mount` on an already-mounted target just fails the oneshot, same
    /// as any other oneshot failure), so this doesn't need to be
    /// restricted to PID 1 the way the one-time essential-filesystem
    /// bootstrap in system_init.rs is.
    fn add_fstab_mounts(graph: &mut DependencyGraph) {
        if unsafe { libc::getuid() } != 0 {
            return;
        }
        let content = match std::fs::read_to_string("/etc/fstab") {
            Ok(content) => content,
            Err(err) => {
                trace!("not generating fstab mount services: {err}");
                return;
            }
        };
        let services = rinit_service::fstab::generate_mount_services(&rinit_service::fstab::parse_fstab(&content));
        Self::merge_fstab_services(graph, services);
    }

    /// Merge freshly generated fstab mount services (and the `local-fs`
    /// bundle) into `graph`, then wire up dependents on them for any
    /// pre-existing node that names one in its own `dependencies`/`requires`
    /// (e.g. `requires = [local-fs]`). That back-edge can never have been
    /// recorded when such a node was originally enabled — fstab-derived
    /// nodes are never persisted to disk (see `add_fstab_mounts` and
    /// `rinit_service::fstab`), so this is the only point where it's ever
    /// known — and it must be redone on every call since it isn't persisted
    /// either. Split out from `add_fstab_mounts` so this merge logic is
    /// exercisable without root or a real `/etc/fstab`.
    fn merge_fstab_services(
        graph: &mut DependencyGraph,
        services: Vec<Service>,
    ) {
        if services.is_empty() {
            return;
        }
        // Skip only the individual entries that collide with an existing node
        // (a user-defined service, or a leftover from a prior run) rather than
        // either dropping the whole batch on one collision or letting
        // add_services silently overwrite the existing node with the
        // generated one.
        let services: Vec<Service> = services
            .into_iter()
            .filter(|service| {
                let collides = graph.nodes.contains_key(service.name());
                if collides {
                    warn!(
                        "not generating fstab mount service {}: a service with that name already exists",
                        service.name()
                    );
                }
                !collides
            })
            .collect();
        if services.is_empty() {
            return;
        }
        let names: Vec<String> = services.iter().map(|s| s.name().to_string()).collect();
        if let Err(err) = graph.add_services(names.clone(), services) {
            warn!("failed to add fstab-generated mount services to the graph: {err}");
            return;
        }

        let mut to_link: Vec<(String, String)> = Vec::new();
        for (dependent_name, node) in &graph.nodes {
            if names.contains(dependent_name) {
                // A fstab node depending on another one (e.g. a nested
                // mount on its parent) is already wired by add_services
                // above.
                continue;
            }
            let mut deps = node.service.dependencies();
            deps.extend(node.service.requires_one().iter().cloned());
            for dep in deps {
                if names.contains(&dep) {
                    to_link.push((dependent_name.clone(), dep));
                }
            }
        }
        for (dependent_name, dep_name) in to_link {
            if let Some(dep_node) = graph.nodes.get_mut(&dep_name) {
                dep_node.add_dependent(dependent_name);
            }
        }
    }

    pub async fn start_all_services(
        &self,
        runlevel: RunLevel,
    ) -> Vec<Result<()>> {
        // This is unsafe because the futures may outlive the current scope
        // We wait on them afterwards and we know that self will outlive them
        // so it's safe to use it
        let (_, futures) = unsafe {
            TokioScope::scope_and_collect(|s| {
                self.live_services.iter().for_each(|(_, live_service)| {
                    s.spawn(async move {
                        if live_service.node.service.should_start()
                            && live_service.node.service.runlevel() == runlevel
                        {
                            // TODO: Generate an order of the services to start and use
                            // start_service_impl
                            self.start_service(live_service).await
                        } else {
                            Ok(())
                        }
                    });
                });
            })
        }
        .await;
        futures
            .into_iter()
            .map(|res| {
                // Here we either lose the system error or the join error
                // let's consider the join error (which could even be a panic)
                // more important
                res.with_context(|_| JoinSnafu)?
            })
            .collect()
    }

    #[async_recursion(?Send)]
    pub async fn start_service(
        &self,
        live_service: &LiveService,
    ) -> Result<()> {
        let mut state = live_service.state();
        if state == ServiceState::Idle(IdleServiceState::Up) {
            return Ok(());
        }
        if matches!(state, ServiceState::Transitioning(_)) {
            state = ServiceState::Idle(live_service.wait_idle_state().await);
        }
        // If the service is down
        if state == ServiceState::Idle(IdleServiceState::Down) {
            trace!("starting service {}", live_service.node.name());
            live_service.update_state(ServiceState::Transitioning(
                TransitioningServiceState::Starting,
            ));
            self.start_dependencies(live_service).await?;
            if let Err(err) = self.start_service_impl(live_service).await {
                // start_service_impl can fail before it ever reaches its own
                // state update (e.g. wait_on_deps_starting rejecting an
                // unmet dependency, or a virtual service's provider failing
                // to start): without this, the service would be left
                // reporting Starting forever instead of Down, and every
                // future wait on it would have to pay its full timeout
                // instead of observing the failure immediately.
                live_service.update_state(ServiceState::Idle(IdleServiceState::Down));
                return Err(err);
            }
        }
        let state = live_service.wait_idle_state().await;
        ensure!(
            state == IdleServiceState::Up,
            ServiceFailedToStartSnafu {
                service: live_service.node.name().to_string(),
            },
        );
        trace!("service {} is {}", live_service.node.name(), state);
        Ok(())
    }

    async fn start_dependencies(
        &self,
        live_service: &LiveService,
    ) -> Result<()> {
        // Run all dependency starts concurrently rather than sequentially
        // aborting on the first error: dependencies are lazy futures, so a
        // sequential `for future in futures { future.await?; }` would bail
        // out on the first failure and never even poll (i.e. never attempt
        // to start) the remaining dependencies. Each dependency's actual
        // success/failure is checked precisely afterwards by
        // wait_on_deps_starting, so failures here are only logged.
        let dep_futures = live_service
            .node
            .service
            .dependencies()
            .into_iter()
            .map(move |dep| async move {
                let Some(dep_service) = self.live_services.get(&dep) else {
                    return;
                };
                if dep_service.wait_idle_state().await == IdleServiceState::Down {
                    if let Err(err) = self.start_service(dep_service).await {
                        trace!(
                            "dependency {dep} of {} failed to start: {err}",
                            live_service.node.name()
                        );
                    }
                }
            });
        future::join_all(dep_futures).await;

        // requires-one is an OR-group: try each candidate that exists in the
        // graph, in file order, and stop at the first that is already up or
        // comes up successfully. A candidate failing to start just means
        // trying the next one — whether the group as a whole was satisfied
        // is checked afterwards in wait_on_deps_starting.
        for dep in live_service.node.service.requires_one() {
            let Some(dep_service) = self.live_services.get(dep) else {
                continue;
            };
            if dep_service.wait_idle_state().await == IdleServiceState::Up {
                break;
            }
            if self.start_service(dep_service).await.is_ok() {
                break;
            }
        }

        Ok(())
    }

    async fn start_service_impl(
        &self,
        live_service: &LiveService,
    ) -> Result<()> {
        trace!("waiting for dependencies of {}", live_service.node.name());
        self.wait_on_deps_starting(live_service).await?;
        trace!("dependencies of {} started", live_service.node.name());
        match &live_service.node.service {
            Service::Longrun(longrun) => {
                trace!("starting supervision for {}", live_service.node.name());
                let longrun = longrun.clone();
                let (stop_tx, stop_rx) = oneshot::channel();
                live_service.stop_tx.replace(Some(stop_tx));
                task::spawn_local(async move {
                    if let Err(err) = supervise_long_lived_process(longrun, stop_rx).await {
                        error!("{err}");
                    }
                });
                trace!("supervision for {} started", live_service.node.name());
            }
            Service::Oneshot(oneshot) => {
                // The script runs in-process: update the state directly
                // instead of doing an IPC round-trip to ourselves, which
                // would depend on another request being served while the
                // caller might hold the graph lock
                let success = match run_short_lived_script(
                    &oneshot.name,
                    &oneshot.start,
                    &oneshot.environment,
                    signal_wait_fun(),
                )
                .await
                {
                    Ok(success) => success,
                    Err(err) => {
                        error!("error running start script of {}: {err}", oneshot.name);
                        false
                    }
                };
                let state = if success {
                    IdleServiceState::Up
                } else {
                    IdleServiceState::Down
                };
                info!("Service {} is {state}", oneshot.name);
                live_service.update_state(ServiceState::Idle(state));
            }
            Service::Bundle(_) => {
                live_service.update_state(ServiceState::Idle(IdleServiceState::Up));
            }
            Service::Virtual(virtual_service) => {
                // Start the first provider that is present in the graph
                let provider_name = virtual_service
                    .providers
                    .iter()
                    .find(|p| self.live_services.contains_key(p.as_str()))
                    .cloned();
                let state = if let Some(provider_name) = provider_name {
                    let provider_live = &self.live_services[&provider_name];
                    self.start_service(provider_live).await?;
                    IdleServiceState::Up
                } else {
                    warn!(
                        "no provider for virtual service {} is present in the graph",
                        live_service.node.name()
                    );
                    IdleServiceState::Down
                };
                live_service.update_state(ServiceState::Idle(state));
            }
        };

        Ok(())
    }

    async fn wait_on_deps_starting(
        &self,
        live_service: &LiveService,
    ) -> Result<()> {
        for dep in live_service.node.service.dependencies() {
            let dep_service = self.live_services.get(&dep).with_context(|| {
                ServiceNotFoundSnafu {
                    service: dep.clone(),
                }
            })?;
            let state = dep_service.wait_idle_state().await;
            ensure!(
                state == IdleServiceState::Up,
                DependencyFailedToStartSnafu {
                    service: live_service.node.name().to_string(),
                    dependency: dep,
                }
            )
        }

        let requires_one = live_service.node.service.requires_one();
        if !requires_one.is_empty() {
            let mut satisfied = false;
            for dep in requires_one {
                if let Some(dep_service) = self.live_services.get(dep) {
                    if dep_service.wait_idle_state().await == IdleServiceState::Up {
                        satisfied = true;
                        break;
                    }
                }
            }
            ensure!(
                satisfied,
                RequiresOneFailedToStartSnafu {
                    service: live_service.node.name().to_string(),
                    group: requires_one.to_vec(),
                }
            );
        }

        Ok(())
    }

    pub async fn stop_service(
        &self,
        live_service: &LiveService,
    ) -> Result<()> {
        let dependents = self.get_dependents(live_service);
        Self::wait_on_dependents_stopping(live_service.node.name(), &dependents).await?;
        self.stop_service_impl(live_service).await
    }

    #[async_recursion(?Send)]
    async fn stop_service_impl(
        &self,
        live_service: &LiveService,
    ) -> Result<()> {
        // A longrun that's between automatic restart attempts reports
        // Idle(Down) momentarily even though its supervision task is still
        // alive (stop_tx is still set) and about to spawn another attempt;
        // it must still be told to stop. Every other case where state is
        // already Idle(Down) really is "nothing to do".
        let genuinely_down = live_service.state() == ServiceState::Idle(IdleServiceState::Down)
            && live_service.stop_tx.borrow().is_none();
        if genuinely_down {
            return Ok(());
        }
        // Idempotent: a Virtual service and its provider can each reach here
        // for the same provider independently (Virtual::dependencies() is
        // empty, so no dependent back-edge orders them relative to each
        // other in stop_all_services), and stop_all_services also marks
        // every service it's about to stop as Transitioning::Stopping up
        // front, before stop_service_impl runs for any of them (see
        // stop_all_services) — so `state()` alone can't tell "already
        // handled" from "about to be handled for the first time". Use a
        // dedicated guard instead: only the first caller to dispatch the
        // stop for this service actually runs it.
        if !live_service.dispatch_stop() {
            return Ok(());
        }
        live_service.update_state(ServiceState::Transitioning(
            TransitioningServiceState::Stopping,
        ));
        match &live_service.node.service {
            Service::Oneshot(oneshot) => {
                if let Some(stop_script) = &oneshot.stop {
                    match run_short_lived_script(
                        &oneshot.name,
                        stop_script,
                        &oneshot.environment,
                        signal_wait_fun(),
                    )
                    .await
                    {
                        Ok(true) => {}
                        Ok(false) => {
                            warn!("stop script of {} failed", oneshot.name);
                        }
                        Err(err) => {
                            error!("error running stop script of {}: {err}", oneshot.name);
                        }
                    }
                }
                // Whatever the stop script did, the service is down now
                info!("Service {} is down", oneshot.name);
                live_service.update_state(ServiceState::Idle(IdleServiceState::Down));
            }
            Service::Longrun(_) => {
                if let Some(stop_tx) = live_service.stop_tx.borrow_mut().take() {
                    stop_tx.send(()).ok();
                }
            }
            Service::Bundle(_) => {
                live_service.update_state(ServiceState::Idle(IdleServiceState::Down));
            }
            Service::Virtual(virtual_service) => {
                // Stop the first present provider that is (or is about to
                // be) up. A provider still starting is awaited first so a
                // start/stop race doesn't leave it running unstopped while
                // this virtual service is marked down.
                for provider_name in &virtual_service.providers {
                    let Some(provider_live) = self.live_services.get(provider_name.as_str())
                    else {
                        continue;
                    };
                    let state = match provider_live.state() {
                        ServiceState::Idle(state) => state,
                        ServiceState::Transitioning(TransitioningServiceState::Starting) => {
                            provider_live.wait_idle_state().await
                        }
                        ServiceState::Transitioning(TransitioningServiceState::Stopping) => {
                            continue
                        }
                    };
                    if state == IdleServiceState::Up {
                        self.stop_service_impl(provider_live).await?;
                        break;
                    }
                }
                live_service.update_state(ServiceState::Idle(IdleServiceState::Down));
            }
        }

        Ok(())
    }

    pub async fn stop_all_services(
        &self,
        runlevel: RunLevel,
    ) {
        // Mark every service that will be stopped as Transitioning up front. Otherwise a
        // dependent whose own stop task hasn't been scheduled yet still reads as a resting
        // Idle(Up), so a concurrently-running dependency's wait_idle_state() check on it
        // returns that stale snapshot immediately instead of actually waiting, letting the
        // dependency stop before its dependent does.
        for live_service in self.live_services.values() {
            if live_service.node.service.runlevel() == runlevel
                && live_service.state() == ServiceState::Idle(IdleServiceState::Up)
            {
                live_service.update_state(ServiceState::Transitioning(
                    TransitioningServiceState::Stopping,
                ));
            }
        }

        // This is unsafe because the futures may outlive the current scope
        // We wait on them afterwards and we know that self will outlive them
        // so it's safe to use it
        let (_res, futures) = unsafe {
            TokioScope::scope_and_collect(|s| {
                for (service, live_service) in &self.live_services {
                    // Skip services that are genuinely down: running a
                    // oneshot's stop script for a service that never
                    // started would be wrong. Services still starting are
                    // stopped as well. A longrun between automatic restart
                    // attempts reports Idle(Down) too, even though its
                    // supervision task is still alive and about to spawn
                    // another attempt (stop_tx is still set in that case);
                    // skipping it here would let it keep restarting right
                    // through shutdown.
                    let genuinely_down = live_service.state()
                        == ServiceState::Idle(IdleServiceState::Down)
                        && live_service.stop_tx.borrow().is_none();
                    if live_service.node.service.runlevel() != runlevel || genuinely_down {
                        continue;
                    }
                    s.spawn(async move {
                        let dependents = self.get_dependents(live_service);
                        for dependent in dependents {
                            // Wait until the dependent is down
                            if dependent.wait_idle_state().await != IdleServiceState::Down {
                                warn!(
                                    "dependent {} of {service} did not go down",
                                    dependent.node.name()
                                );
                            }
                        }
                        if let Err(err) = self.stop_service_impl(live_service).await {
                            error!("failed to stop service {service}: {err}");
                        }

                        // Wait for the service to reach an idle (down) state
                        if live_service.wait_idle_state().await != IdleServiceState::Down {
                            warn!("service {service} did not stop cleanly");
                        }
                    });
                }
            })
        }
        .await;
        for future in futures {
            if let Err(err) = future {
                error!("task panicked while stopping service: {err}");
            }
        }
    }

    pub fn get_service(
        &self,
        name: &str,
    ) -> Result<&LiveService> {
        if self.live_services.contains_key(name) {
            Ok(&self.live_services[name])
        } else {
            ServiceNotFoundSnafu {
                service: name.to_string(),
            }
            .fail()?
        }
    }

    fn get_dependents(
        &self,
        live_service: &LiveService,
    ) -> Vec<&LiveService> {
        let mut dependents: Vec<&LiveService> = live_service
            .node
            .dependents
            .iter()
            .filter_map(|dependent| {
                let dependent_service = self.live_services.get(dependent);
                if dependent_service.is_none() {
                    // Can happen when a graph reload removed the dependent
                    warn!(
                        "dependent {dependent} of {} is not in the live graph",
                        live_service.node.name()
                    );
                }
                dependent_service
            })
            .collect();

        // A provider has no direct graph edge to the Virtual service(s) it
        // backs (Virtual::dependencies() is always empty, so
        // populate_dependents never links a provider to it): its own
        // independent stop task (spawned by stop_all_services because the
        // provider itself is Up) otherwise has no reason to wait for
        // whatever depends on the virtual name before tearing the provider
        // down. Pull in that Virtual service's *own* dependents here — not
        // the Virtual service itself: waiting for the Virtual service to
        // reach Down would deadlock, since reaching Down is exactly what
        // its own stop_service_impl call (which stops this same provider)
        // is doing. Waiting for the same real dependents the Virtual
        // service's own task is already waiting for gives the same
        // ordering without the cycle — whichever of the two tasks gets
        // there first performs the actual stop (see dispatch_stop).
        if live_service.state() != ServiceState::Idle(IdleServiceState::Down) {
            for other in self.live_services.values() {
                if let Service::Virtual(virtual_service) = &other.node.service {
                    if virtual_service
                        .providers
                        .iter()
                        .any(|p| p == live_service.node.name())
                    {
                        dependents.extend(
                            other
                                .node
                                .dependents
                                .iter()
                                .filter_map(|d| self.live_services.get(d)),
                        );
                    }
                }
            }
        }

        dependents
    }

    async fn wait_on_dependents_stopping(
        name: &str,
        dependents: &[&LiveService],
    ) -> Result<()> {
        let dependents_running = tokio_stream::iter(dependents
            .iter())
            // Run this sequentially since we can't stop until each has been stopped
            .then(move |dependent| async move {
                (dependent, dependent.wait_idle_state().await)
            })
            .filter_map(|(dependent, state)|
                match state {
                    IdleServiceState::Down => None,
                    IdleServiceState::Up => Some(dependent),
                })
            .map(|live_service| live_service.node.name().to_owned())
            .collect::<Vec<String>>()
            .await;

        ensure!(
            dependents_running.is_empty(),
            DependentsStillRunningSnafu {
                service: name.to_string(),
                dependents: dependents_running,
            }
        );
        Ok(())
    }

    pub async fn reload_dependency_graph(&mut self) -> Result<()> {
        let graph_file = self.config.graph_filename();
        ensure!(
            graph_file.exists(),
            DependencyGraphNotFoundSnafu {
                path: graph_file.to_string_lossy()
            }
        );
        let mut dep_graph =
            DependencyGraph::load(&graph_file).with_context(|_| LoadGraphSnafu)?;
        // Regenerate fstab-derived mount services the same way `new()` does:
        // they're never persisted to disk (generator semantics, not
        // enable/disable state), so without this every reload would treat
        // them as removed and tear them down.
        Self::add_fstab_mounts(&mut dep_graph);

        // Assume that the depedency graph only contains services that are needed
        // and that is correct. This way we can skip checking dependencies and other
        // requirements, and skip directly to checking service per service.
        // https://github.com/danyspin97/tt/blob/master/src/svc/live_service_graph.cpp
        #[derive(Clone, Copy)]
        enum Diff {
            Removed,
            Added,
            Updated,
        }

        let mut services: HashMap<String, Diff> = self
            .live_services
            .keys()
            .map(|name| (name.clone(), Diff::Removed))
            .collect();
        for name in dep_graph.nodes.keys() {
            services
                .entry(name.clone())
                .and_modify(|diff| *diff = Diff::Updated)
                .or_insert(Diff::Added);
        }

        // Reserve memory for new services in advance, do not panic on memory allocation
        // fail
        self.live_services.reserve(
            services
                .values()
                .filter(|diff| matches!(diff, Diff::Added))
                .count(),
        );
        for (name, diff) in services {
            match diff {
                // There is a new service, add it to the graph without starting it
                Diff::Added => {
                    let new = LiveService::new(dep_graph.nodes.swap_remove(&name).unwrap());
                    self.live_services.insert(name, new);
                }
                // This service is only in the live state and not in the new
                // dependency graph; mark it for removal
                Diff::Removed => {
                    let state = self.live_services[&name].state();
                    // If a service is already down, remove it right away
                    if matches!(state, ServiceState::Idle(IdleServiceState::Down)) {
                        self.live_services.swap_remove(&name);
                    } else {
                        self.live_services[&name].remove = true;
                    }
                }
                // This service is in both graphs, update it now/later
                Diff::Updated => {
                    let new_live_service =
                        LiveService::new(dep_graph.nodes.swap_remove(&name).unwrap());
                    let state = self.live_services[&name].state();
                    // If a service is already down, just update it with
                    // the new one
                    if state == ServiceState::Idle(IdleServiceState::Down) {
                        new_live_service.update_state(state);
                        self.live_services[&name] = new_live_service;
                        // Keep the current state
                    } else {
                        // The full definition swap is deferred (see
                        // apply_pending_updates/update_service) so an
                        // actively-running service isn't disrupted, but its
                        // *dependents* must not wait for that: merge them
                        // into the still-running node right away, or a
                        // dependent newly added by this reload wouldn't be
                        // waited on by stop_all_services/stop_service until
                        // the swap eventually happens, letting this service
                        // be stopped out from under it in the meantime.
                        // Extending (never replacing) the set means a
                        // dependent this reload actually removed just lingers
                        // a bit longer — over-waiting, not under-waiting.
                        self.live_services[&name]
                            .node
                            .dependents
                            .extend(new_live_service.node.dependents.iter().cloned());
                        self.live_services[&name].new = Some(Box::new(new_live_service));
                    }
                }
            }
        }

        Ok(())
    }

    pub fn update_service_state(
        &self,
        name: &str,
        state: IdleServiceState,
    ) -> Result<()> {
        let live_service = self.get_service(name)?;
        live_service.update_state(ServiceState::Idle(state));
        Ok(())
    }

    pub fn update_service(
        &mut self,
        name: &str,
    ) -> Result<()> {
        let live_service = self.live_services.get(name).with_context(|| {
            ServiceNotFoundSnafu {
                service: name.to_string(),
            }
        })?;

        // the service is marked for removal
        if live_service.remove {
            // remove in O(1)
            self.live_services.swap_remove(name);
        // There is a new version of this service
        } else if live_service.new.is_some() {
            let entry = self.live_services.entry(name.to_string());
            // Update entry in-place
            entry.and_modify(|live_service| {
                let new_live_service = live_service.new.take().unwrap();
                new_live_service.update_state(ServiceState::Idle(IdleServiceState::Down));
                *live_service = *new_live_service;
            });
        }
        Ok(())
    }

    pub fn check_runlevel(
        &self,
        name: &str,
        runlevel: RunLevel,
    ) -> Result<()> {
        ensure!(
            self.get_service(name)?.node.service.runlevel() == runlevel,
            RunLevelMustMatchSnafu { service: name }
        );

        Ok(())
    }
}

#[cfg(test)]
mod test {
    use rinit_service::{
        graph::Node,
        types::{
            Oneshot,
            Script,
            ScriptEnvironment,
            ScriptPrefix,
            Virtual,
        },
    };

    use super::*;

    fn oneshot_with_stop(
        name: &str,
        stop_cmd: String,
    ) -> Service {
        Service::Oneshot(Oneshot {
            name: name.to_string(),
            start: Script::new(ScriptPrefix::Bash, "exit 0".to_string()),
            stop: Some(Script::new(ScriptPrefix::Bash, stop_cmd)),
            options: rinit_service::types::ServiceOptions::new(),
            environment: ScriptEnvironment::new(),
        })
    }

    /// A Virtual service and its provider have no static graph edge to each
    /// other (Virtual::dependencies() is empty), so stop_all_services can
    /// reach the provider through two independent paths: the provider's own
    /// spawned stop task, and the Virtual service's stop_service_impl
    /// internally stopping its provider. Combined with stop_all_services
    /// pre-marking every service it's about to stop as
    /// Transitioning::Stopping up front (for ordering, before either path
    /// actually runs), a state-based "already stopping" guard sees that
    /// pre-mark and treats the service as already handled — so the stop
    /// script would never run at all. A dispatch-flag guard must instead
    /// let exactly one of the two paths run it.
    #[tokio::test]
    async fn stop_all_services_runs_a_shared_providers_stop_script_exactly_once() {
        // stop_all_services spawns via TokioScope, which requires a
        // LocalSet in scope (same as production: it always runs inside
        // main.rs's `local.run_until(...)`).
        tokio::task::LocalSet::new()
            .run_until(async {
                let marker = std::env::temp_dir().join(format!(
                    "rinit-test-stop-once-{:?}",
                    std::thread::current().id()
                ));
                let _ = std::fs::remove_file(&marker);

                let mut graph = LiveServiceGraph::new(Dirs::default()).unwrap();
                graph.live_services.clear();

                let provider = LiveService::new(Node::new(oneshot_with_stop(
                    "cronie",
                    format!("echo stopped >> {}", shell_words::quote(&marker.to_string_lossy())),
                )));
                provider.update_state(ServiceState::Idle(IdleServiceState::Up));
                graph.live_services.insert("cronie".to_string(), provider);

                let virtual_service = LiveService::new(Node::new(Service::Virtual(Virtual {
                    name: "cron".to_string(),
                    providers: vec!["cronie".to_string()],
                })));
                virtual_service.update_state(ServiceState::Idle(IdleServiceState::Up));
                graph.live_services.insert("cron".to_string(), virtual_service);

                graph.stop_all_services(RunLevel::Default).await;

                assert_eq!(
                    graph.live_services["cronie"].state(),
                    ServiceState::Idle(IdleServiceState::Down)
                );
                assert_eq!(
                    graph.live_services["cron"].state(),
                    ServiceState::Idle(IdleServiceState::Down)
                );

                let content = std::fs::read_to_string(&marker).unwrap_or_default();
                let _ = std::fs::remove_file(&marker);
                assert_eq!(
                    content.lines().count(),
                    1,
                    "the provider's stop script must run exactly once: zero would mean \
                     the idempotency guard swallowed the only real attempt, two would \
                     mean the virtual/provider race double-ran it"
                );
            })
            .await;
    }

    /// If start_service_impl fails after start_service has already marked
    /// the service Transitioning::Starting (e.g. an unmet hard dependency,
    /// caught by wait_on_deps_starting), the service must not be left
    /// reporting Starting forever: it should read back as Down immediately.
    #[tokio::test]
    async fn start_service_resets_to_down_when_a_dependency_is_missing() {
        let graph = LiveServiceGraph::new(Dirs::default()).unwrap();

        let mut options = rinit_service::types::ServiceOptions::new();
        options.dependencies = vec!["missing".to_string()];
        let service = LiveService::new(Node::new(Service::Oneshot(Oneshot {
            name: "needs-missing".to_string(),
            start: Script::new(ScriptPrefix::Bash, "exit 0".to_string()),
            stop: None,
            options,
            environment: ScriptEnvironment::new(),
        })));

        let res = graph.start_service(&service).await;
        assert!(res.is_err());
        assert_eq!(service.state(), ServiceState::Idle(IdleServiceState::Down));
    }

    /// A service that names the never-persisted "local-fs" bundle in its own
    /// `requires` can only have that resolved once the live graph actually
    /// contains a "local-fs" node (generated fresh by merge_fstab_services);
    /// on disk there was never a node to record the back-edge against. This
    /// exercises both halves: that add_services (now that dependency_graph.rs
    /// treats "local-fs" as a well-known external dependency) accepts the
    /// edge in the first place, and that merge_fstab_services wires up the
    /// resulting dependents once a real "local-fs" node shows up.
    #[test]
    fn merge_fstab_services_wires_dependents_for_a_preexisting_requires() {
        let mut graph = DependencyGraph::new();
        let mut options = rinit_service::types::ServiceOptions::new();
        options.requires = vec![rinit_service::fstab::LOCAL_FS_BUNDLE.to_string()];
        graph
            .add_services(
                vec!["myservice".to_string()],
                vec![Service::Oneshot(Oneshot {
                    name: "myservice".to_string(),
                    start: Script::new(ScriptPrefix::Bash, "exit 0".to_string()),
                    stop: None,
                    options,
                    environment: ScriptEnvironment::new(),
                })],
            )
            .unwrap();

        let entries = rinit_service::fstab::parse_fstab("/dev/sda1 /data ext4 defaults 0 2\n");
        let services = rinit_service::fstab::generate_mount_services(&entries);
        LiveServiceGraph::merge_fstab_services(&mut graph, services);

        let local_fs = graph
            .nodes
            .get(rinit_service::fstab::LOCAL_FS_BUNDLE)
            .expect("merge_fstab_services must have added the local-fs node");
        assert!(
            local_fs.dependents.contains("myservice"),
            "myservice's requires=[local-fs] must be reflected as a dependent on the \
             freshly generated local-fs node"
        );
    }
}

