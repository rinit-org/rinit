use anyhow::{
    ensure,
    Result,
};
use clap::Parser;
use rinit_ipc::{
    AsyncConnection,
    Reply,
    Request,
};
use rinit_service::types::RunLevel;

use crate::Dirs;

#[derive(Parser)]
pub struct RestartCommand {
    #[clap(long, default_value_t)]
    runlevel: RunLevel,
    services: Vec<String>,
}

impl RestartCommand {
    pub async fn run(
        self,
        _config: Dirs,
    ) -> Result<()> {
        ensure!(
            !(1..self.services.len()).any(|i| self.services[i..].contains(&self.services[i - 1])),
            "duplicated service found"
        );

        let mut conn = AsyncConnection::new_host_address().await?;
        let mut error = false;
        for service in self.services {
            let request = Request::RestartService {
                service: service.clone(),
                runlevel: self.runlevel,
            };
            match conn.send_request(request).await?? {
                Reply::Success(success) => {
                    if success {
                        println!("Service {service} restarted successfully.");
                    } else {
                        eprintln!("Service {service} failed to restart.");
                        error = true;
                    }
                }
                _ => {
                    eprintln!("Unexpected reply for service {service}.");
                    error = true;
                }
            }
        }

        if error {
            std::process::exit(1);
        }
        Ok(())
    }
}
