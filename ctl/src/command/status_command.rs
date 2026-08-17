use eyre::Result;
use clap::Parser;
use itertools::Itertools;
use rinit_ipc::{
    AsyncConnection,
    Reply,
    Request,
    RequestError,
};
use rinit_service::service_state::{
    IdleServiceState,
    ServiceState,
    TransitioningServiceState,
};

use crate::{
    util::ensure_no_duplicates,
    Dirs,
};

/// ANSI color codes — only emitted when stdout is a terminal.
fn colored_state(state: &ServiceState) -> String {
    let is_tty = unsafe { libc::isatty(libc::STDOUT_FILENO) } == 1;
    if !is_tty {
        return state.to_string();
    }
    match state {
        ServiceState::Idle(IdleServiceState::Up) => format!("\x1b[32m{state}\x1b[0m"),
        ServiceState::Idle(IdleServiceState::Down) => format!("\x1b[31m{state}\x1b[0m"),
        ServiceState::Transitioning(TransitioningServiceState::Starting) => {
            format!("\x1b[33m{state}\x1b[0m")
        }
        ServiceState::Transitioning(TransitioningServiceState::Stopping) => {
            format!("\x1b[33m{state}\x1b[0m")
        }
    }
}

/// Show the current state of services.
///
/// With no arguments, shows the state of every service known to rinit.
#[derive(Parser)]
pub struct StatusCommand {
    /// Names of the services to show; defaults to all services
    services: Vec<String>,
}

impl StatusCommand {
    pub async fn run(
        self,
        _config: Dirs,
    ) -> Result<()> {
        ensure_no_duplicates(&self.services)?;

        let states = if self.services.is_empty() {
            let mut conn = AsyncConnection::new_host_address().await?;
            let request = Request::ServicesStatus;
            let res: Result<Reply, RequestError> = conn.send_request(request).await?;
            match res {
                Ok(reply) => {
                    match reply {
                        Reply::ServicesStates(states) => states,
                        _ => {
                            eprintln!("received an unexpected reply");
                            Vec::new()
                        }
                    }
                }
                Err(err) => {
                    eprintln!("{err}");
                    Vec::new()
                }
            }
        } else {
            // The requests go over a single connection, so they are
            // sequential anyway; a plain loop needs no shared connection
            let mut conn = AsyncConnection::new_host_address().await?;
            let mut states = Vec::with_capacity(self.services.len());
            for service in self.services {
                match conn.send_request(Request::ServiceStatus(service)).await? {
                    Ok(Reply::ServiceState(service, state)) => states.push((service, state)),
                    Ok(_) => eprintln!("received an unexpected reply"),
                    Err(err) => eprintln!("{err}"),
                }
            }
            states
        };
        let sorted: Vec<_> = states
            .iter()
            .sorted_by(|a, b| Ord::cmp(&a.0, &b.0))
            .collect();

        // Compute the longest name for column alignment
        let name_width = sorted
            .iter()
            .map(|(name, _)| name.len())
            .max()
            .unwrap_or(0)
            .max(4); // at least as wide as "NAME"

        println!("{:<name_width$}  STATUS", "NAME");
        println!("{}", "-".repeat(name_width + 2 + 8));

        for (name, state) in &sorted {
            println!(
                "{:<name_width$}  {}",
                name,
                colored_state(state),
                name_width = name_width,
            );
        }

        Ok(())
    }
}
