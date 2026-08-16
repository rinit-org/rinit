use std::time::Duration;

use eyre::{
    WrapErr,
    Result,
};
use nix::{
    sys::signal::{
        kill,
        Signal,
    },
    unistd::Pid,
};
use tokio::time::timeout;
use tracing::warn;

use crate::supervision::SupervisedChild;

pub async fn kill_process(
    mut child: SupervisedChild,
    down_signal: i32,
    timeout_kill: u32,
) -> Result<()> {
    let child_id = match child.id() {
        Some(id) => id as i32,
        None => {
            // Process already exited; nothing to kill
            return Ok(());
        }
    };
    // The child was started as the leader of its own process group; signal
    // the whole group so the service's children get the graceful signal too,
    // instead of only ever seeing the final SIGKILL sweep
    let child_pgrp = Pid::from_raw(-child_id);
    let signal = Signal::try_from(down_signal).unwrap_or(Signal::SIGTERM);
    kill(child_pgrp, signal).with_context(|| format!("unable to send signal {:?}", signal))?;
    let timeout_res = timeout(Duration::from_millis(timeout_kill as u64), child.wait()).await;
    if let Ok(exit_status) = timeout_res {
        exit_status.context("unable to call wait")?;
    } else {
        warn!(
            "the process didn't exit after signal {} and waiting {}ms. Sending SIGKILL",
            signal, timeout_kill
        );
        kill(child_pgrp, Signal::SIGKILL).context("unable to send signal SIGKILL")?;
        child.wait().await.context("unable to call wait after SIGKILL")?;
    }

    // The process might have spawned other processes; if it didn't clean them
    // up, sweep the group with SIGKILL. ESRCH means the group is already gone
    let res = kill(child_pgrp, Signal::SIGKILL);
    match res {
        Ok(_) => warn!("There were lingering children of the process. Killing them with SIGKILL."),
        Err(errno) => {
            if !matches!(errno, nix::errno::Errno::ESRCH) {
                res.context("unable to send signal SIGKILL to process group")?
            }
        }
    }

    Ok(())
}
