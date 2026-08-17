use eyre::{
    bail,
    ensure,
    WrapErr,
    Result,
};
use clap::Parser;
use rinit_ipc::{
    AsyncConnection,
    Request,
};
use rinit_parser::parse_services;
use rinit_service::{
    graph::DependencyGraph,
    types::RunLevel,
};

use crate::{
    util::{
        ensure_no_duplicates,
        start_service,
    },
    Dirs,
};

/// Enable one or more services.
///
/// The named services and their dependencies are parsed and added to the
/// dependency graph. By default each service is enabled independently: if
/// one fails, the others are still processed and the graph is saved after
/// each success. Enabled services are not started unless --start is passed.
#[derive(Parser)]
pub struct EnableCommand {
    /// Names of the services to enable
    #[clap(required = true)]
    services: Vec<String>,
    /// Enable all the given services as a single, all-or-nothing change
    /// instead of one by one
    #[clap(long = "atomic-changes")]
    pub atomic_changes: bool,
    /// Start each service right after enabling it
    #[clap(short, long = "start")]
    pub start: bool,
    /// Runlevel the services must belong to (boot or default)
    #[clap(long, default_value_t)]
    runlevel: RunLevel,
    /// Stop at the first service that fails to enable or start, instead of
    /// continuing with the rest
    #[clap(long)]
    stop_at_errors: bool,
}

impl EnableCommand {
    pub async fn run(
        self,
        dirs: Dirs,
    ) -> Result<()> {
        ensure_no_duplicates(&self.services)?;
        let graph_file = dirs.graph_filename();
        let mut graph =
            DependencyGraph::load(&graph_file).context("unable to load the dependency graph")?;

        let uid = unsafe { libc::getuid() };
        let system_mode = uid == 0;

        let mut success = true;
        if self.atomic_changes {
            let services = parse_services(self.services.clone(), &dirs, system_mode)
                .context("unable to parse services")?;
            // The dependency graph ensure that all the dependencies have the same runlevel
            // So we just check that we the services passed on the command line are the
            // same runlevel requested
            ensure!(
                services
                    .iter()
                    .filter(|service| self.services.contains(&service.name().to_string()))
                    .all(|service| service.runlevel() == self.runlevel),
                "service {} must be of the runlevel {:?}",
                services
                    .iter()
                    .filter(|service| self.services.contains(&service.name().to_string()))
                    .find(|service| service.runlevel() != self.runlevel)
                    .unwrap()
                    .name(),
                self.runlevel
            );
            graph
                .add_services(self.services.clone(), services)
                .context("unable to add the parsed services to the dependency graph")?;
            graph
                .save(&graph_file)
                .context("unable to save the dependency graph")?;
            println!("All the services have been enabled.");
            // In this case we have enabled all services at once
            // Ask for a graph reload
            if let Ok(mut conn) = AsyncConnection::new_host_address().await {
                let request = Request::ReloadGraph;
                conn.send_request(request).await??;

                // If the user asked us to start the services, try to start them one by one
                if self.start {
                    for service in &self.services {
                        match start_service(&mut conn, service, self.runlevel).await {
                            Ok(true) => println!("Service {service} started successfully."),
                            Ok(false) => {
                                println!("Service {service} failed to start.");
                                success = false;
                            }
                            Err(err) => {
                                eprintln!("Service {service} failed to start: {err}");
                                success = false;
                            }
                        }
                    }
                }
            } else {
                // We couldn't connect. In case --start has been passed, this is considered an
                // error
                ensure!(
                    !self.start,
                    "Could not start services because we couldn't connect ot the service control \
                     daemon"
                )
            }
        } else {
            let mut conn = if let Ok(conn) = AsyncConnection::new_host_address().await {
                Some(conn)
            } else {
                if self.start {
                    eprintln!(
                        "Could not connect to the service control daemon, services won't be \
                         started"
                    )
                }
                None
            };

            let add_service = |service: &str, graph: &mut DependencyGraph| -> Result<()> {
                let services = parse_services(vec![service.to_owned()], &dirs, system_mode)
                    .with_context(|| {
                        format!("unable to parse service {service} and its dependencies")
                    })?;
                ensure!(
                    services
                        .iter()
                        .find(|s| service == s.name())
                        .unwrap()
                        .runlevel()
                        == self.runlevel,
                    "service {service} must be of the runlevel {:?}",
                    self.runlevel
                );
                graph
                    .add_services(vec![service.to_owned()], services)
                    .with_context(|| {
                        format!(
                            "unable to add service {service} and its dependencies to the \
                             dependency graph"
                        )
                    })?;

                Ok(())
            };
            for service in self.services {
                let res = add_service(&service, &mut graph)
                    .with_context(|| format!("Could not enable service {service}"));
                if let Err(err) = res {
                    if self.stop_at_errors {
                        bail!(err);
                    }
                    eprintln!("{err}");
                    success = false;
                    // The service was not added; don't save the graph and
                    // don't announce or start it
                    continue;
                }
                // Save after each service, so that in case of any error we
                // have already persisted the ones enabled so far
                graph
                    .save(&graph_file)
                    .context("unable to save the dependency graph")?;
                println!("Service {service} has been enabled");
                if let Some(conn) = &mut conn {
                    let request = Request::ReloadGraph;
                    conn.send_request(request).await??;

                    if self.start {
                        match start_service(conn, &service, self.runlevel)
                            .await
                            .with_context(|| format!("Could not start service {service}"))
                        {
                            Ok(true) => println!("Service {service} started successfully."),
                            Ok(false) => {
                                if self.stop_at_errors {
                                    bail!("Service {service} failed to start.");
                                }
                                println!("Service {service} failed to start.");
                                success = false;
                            }
                            Err(err) => {
                                if self.stop_at_errors {
                                    bail!(err);
                                }
                                eprintln!("{err}");
                                success = false;
                            }
                        }
                    }
                }
            }
        }

        if !success {
            eprintln!("Could not complete the operation successfully");
            std::process::exit(1);
        }

        Ok(())
    }
}
