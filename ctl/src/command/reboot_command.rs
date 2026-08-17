use eyre::Result;
use clap::Parser;
use rinit_ipc::{
    AsyncConnection,
    Request,
};

use crate::Dirs;

/// Stop all services and reboot the system.
#[derive(Parser)]
pub struct RebootCommand {}

impl RebootCommand {
    pub async fn run(
        self,
        _config: Dirs,
    ) -> Result<()> {
        let mut conn = AsyncConnection::new_host_address().await?;
        conn.send_request(Request::Reboot).await??;
        Ok(())
    }
}
