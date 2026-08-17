use clap::Parser;
use eyre::Result;
use rinit_ipc::Request;
use rinit_service::types::RunLevel;

use crate::{
    util::send_service_requests,
    Dirs,
};

/// Restart one or more services.
#[derive(Parser)]
pub struct RestartCommand {
    /// Runlevel the services must belong to (boot or default)
    #[clap(long, default_value_t)]
    runlevel: RunLevel,
    /// Names of the services to restart
    #[clap(required = true)]
    services: Vec<String>,
}

impl RestartCommand {
    pub async fn run(
        self,
        _config: Dirs,
    ) -> Result<()> {
        let runlevel = self.runlevel;
        send_service_requests(self.services, "restart", "restarted", move |service| {
            Request::RestartService { service, runlevel }
        })
        .await
    }
}
