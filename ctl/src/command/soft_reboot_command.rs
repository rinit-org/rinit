use eyre::Result;
use clap::Parser;
use rinit_ipc::{
    AsyncConnection,
    Request,
};

use crate::Dirs;

/// Stop all services and re-execute rinit without rebooting the system.
#[derive(Parser)]
pub struct SoftRebootCommand {}

impl SoftRebootCommand {
    pub async fn run(
        self,
        _config: Dirs,
    ) -> Result<()> {
        let mut conn = AsyncConnection::new_host_address().await?;
        conn.send_request(Request::SoftReboot).await??;
        Ok(())
    }
}
