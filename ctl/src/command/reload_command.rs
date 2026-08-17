use eyre::Result;
use clap::Parser;
use rinit_ipc::{
    AsyncConnection,
    Request,
};

use crate::Dirs;

/// Ask rinit to reload the dependency graph from disk.
#[derive(Parser)]
pub struct ReloadCommand {}

impl ReloadCommand {
    pub async fn run(
        self,
        _config: Dirs,
    ) -> Result<()> {
        let mut conn = AsyncConnection::new_host_address().await?;
        conn.send_request(Request::ReloadGraph).await??;

        Ok(())
    }
}
