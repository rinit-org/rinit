use clap::Parser;
use eyre::Result;
use rinit_ipc::Request;
use rinit_service::types::RunLevel;

use crate::{
    util::send_service_requests,
    Dirs,
};

#[derive(Parser)]
pub struct StopCommand {
    #[clap(long, default_value_t)]
    runlevel: RunLevel,
    #[clap(required = true)]
    services: Vec<String>,
}

impl StopCommand {
    pub async fn run(
        self,
        _config: Dirs,
    ) -> Result<()> {
        let runlevel = self.runlevel;
        send_service_requests(self.services, "stop", "stopped", move |service| {
            Request::StopService { service, runlevel }
        })
        .await
    }
}
