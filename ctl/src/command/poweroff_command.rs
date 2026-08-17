use eyre::Result;
use clap::Parser;
use rinit_ipc::{
    AsyncConnection,
    Request,
};

use crate::Dirs;

/// Stop all services and power off the system.
#[derive(Parser)]
pub struct PoweroffCommand {}

impl PoweroffCommand {
    pub async fn run(
        self,
        _config: Dirs,
    ) -> Result<()> {
        let mut conn = AsyncConnection::new_host_address().await?;
        conn.send_request(Request::Poweroff).await??;
        Ok(())
    }
}
