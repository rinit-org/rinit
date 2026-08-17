use eyre::{
    ContextCompat,
    ensure,
    WrapErr,
    Result,
};
use clap::Parser;
use rinit_ipc::{
    AsyncConnection,
    Request,
};
use rinit_service::{
    graph::DependencyGraph,
    types::RunLevel,
};

use crate::{
    util::ensure_no_duplicates,
    Dirs,
};

/// Disable one or more previously enabled services.
///
/// This removes the services from the dependency graph; it does not stop
/// them if they are currently running (use `rctl stop` for that).
#[derive(Parser)]
pub struct DisableCommand {
    /// Names of the services to disable
    #[clap(required = true)]
    services: Vec<String>,
    /// Disable all the given services as a single, all-or-nothing change
    /// instead of one by one
    #[clap(long = "atomic-changes")]
    pub atomic_changes: bool,
    /// Runlevel the services must belong to (boot or default)
    #[clap(long, default_value_t)]
    runlevel: RunLevel,
}

impl DisableCommand {
    pub async fn run(
        self,
        config: Dirs,
    ) -> Result<()> {
        ensure_no_duplicates(&self.services)?;
        let graph_file = config.graph_filename();
        ensure!(
            graph_file.exists(),
            "the graph has not been initialized yet"
        );
        let mut graph =
            DependencyGraph::load(&graph_file).context("unable to load the dependency graph")?;
        if self.atomic_changes {
            for service in &self.services {
                // Check runlevel of all services to disable
                // same as EnableCommand
                ensure!(
                    graph
                        .nodes
                        .get(service)
                        .with_context(|| format!("the service {service} is not enabled"))?
                        .service
                        .runlevel()
                        == self.runlevel,
                    "service {service} must be of the runlevel {:?}",
                    self.runlevel
                )
            }
            graph
                .disable_services(self.services)
                .context("unable to remove services in the dependency graph")?;

            println!("All the services have been disabled.");
        } else {
            self.services
                .into_iter()
                .try_for_each(|service| -> Result<()> {
                    ensure!(
                        graph
                            .nodes
                            .get(&service)
                            .with_context(|| format!("the service {service} is not enabled"))?
                            .service
                            .runlevel()
                            == self.runlevel,
                        "service {service} must be of the runlevel {:?}",
                        self.runlevel
                    );
                    graph
                        .disable_services(vec![service.clone()])
                        .with_context(|| {
                            format!("unable to disable service {service} in the dependency graph")
                        })?;
                    println!("The service {service} has been disabled.");
                    Ok(())
                })?;
        }

        graph
            .save(&graph_file)
            .context("unable to save the dependency graph")?;

        if let Ok(mut conn) = AsyncConnection::new_host_address().await {
            let request = Request::ReloadGraph;
            conn.send_request(request).await??;
        } else {
            eprintln!("unable to connect to the rinit service, the graph will be reloaded on next start");
        }

        Ok(())
    }
}
