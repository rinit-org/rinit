use std::{
    cell::RefCell,
    rc::Rc,
};

use anyhow::{
    ensure,
    Result,
};
use clap::Parser;
use futures::stream::StreamExt;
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

use crate::Dirs;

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

#[derive(Parser)]
pub struct StatusCommand {
    services: Vec<String>,
}

impl StatusCommand {
    pub async fn run(
        self,
        _config: Dirs,
    ) -> Result<()> {
        // TODO: Print duplicated service
        ensure!(
            !(1..self.services.len()).any(|i| self.services[i..].contains(&self.services[i - 1])),
            "duplicated service found"
        );

        let states = if self.services.is_empty() {
            let mut conn = AsyncConnection::new_host_address().await?;
            let request = Request::ServicesStatus();
            let res: Result<Reply, RequestError> = conn.send_request(request).await?;
            match res {
                Ok(reply) => {
                    match reply {
                        Reply::ServicesStates(states) => states,
                        _ => unreachable!(),
                    }
                }
                Err(err) => {
                    eprintln!("{err}");
                    Vec::new()
                }
            }
        } else {
            let conn = Rc::new(RefCell::new(AsyncConnection::new_host_address().await?));
            futures::stream::iter(
                self.services
                    .into_iter()
                    .map(|service| (service, conn.clone())),
            )
            .filter_map(move |(service, conn)| async move {
                let request = Request::ServiceStatus(service);
                match conn.borrow_mut().send_request(request).await {
                    Ok(res) => {
                        match res {
                            Ok(reply) => Some(reply),
                            Err(err) => {
                                eprintln!("{err}");
                                None
                            }
                        }
                    }
                    Err(err) => {
                        eprintln!("{err}");
                        None
                    }
                }
            })
            .map(|reply| {
                match reply {
                    Reply::ServiceState(service, state) => (service, state),
                    _ => unreachable!(),
                }
            })
            .collect()
            .await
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

        println!("{:<name_width$}  {}", "NAME", "STATUS", name_width = name_width);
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
