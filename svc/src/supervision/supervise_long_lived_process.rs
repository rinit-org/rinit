use std::time::Duration;

use anyhow::{
    Context,
    Result,
};
use rinit_ipc::{
    AsyncConnection,
    Request,
};
use rinit_service::types::Longrun;
use tokio::{
    process::Child,
    select,
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};
use tracing::{
    info,
    warn,
};

use crate::supervision::{
    exec_script,
    kill_process,
    log_output,
    run_short_lived_script,
    signal_wait::{
        signal_wait,
        signal_wait_fun,
    },
};

struct RunningScript {
    child: Child,
    logger: JoinHandle<Result<()>>,
    logger_stop: oneshot::Sender<()>,
}

/// Try to start the longrun process, retrying up to max_deaths times.
///
/// Returns `Ok(Some(RunningScript))` when the process has been running for at
/// least `script.timeout` ms (considered stable). Returns `Ok(None)` if max
/// deaths were exceeded, a stop was requested, or a signal was received.
async fn try_start_process(
    longrun: &Longrun,
    stop_rx: &mut oneshot::Receiver<()>,
) -> Result<Option<RunningScript>> {
    let script = &longrun.run;
    let script_timeout = Duration::from_millis(script.timeout as u64);
    let mut time_tried = 0u8;

    loop {
        let mut child = exec_script(script, &longrun.environment)
            .await
            .context("unable to execute script")?;
        let (logger_stop, logger_rx) = oneshot::channel();
        let logger = tokio::task::spawn(log_output(
            child.stdout.take().unwrap(),
            child.stderr.take().unwrap(),
            logger_rx,
        ));

        let running = select! {
            timeout_res = timeout(script_timeout, child.wait()) => {
                if let Ok(exit_status) = timeout_res {
                    // Process exited before the stability timeout — count as a death
                    let status = exit_status.context("unable to call wait on child")?;
                    warn!("process exited with {status}");
                    logger_stop.send(()).ok();
                    logger.await??;
                    time_tried += 1;
                    if time_tried == longrun.run.max_deaths {
                        return Ok(None);
                    }
                    if let Some(finish) = &longrun.finish {
                        let _ = run_short_lived_script(
                            finish,
                            &longrun.environment,
                            signal_wait_fun(),
                        )
                        .await;
                    }
                    None // retry
                } else {
                    // Still running past timeout — process is stable
                    Some(RunningScript { child, logger, logger_stop })
                }
            }
            _ = &mut *stop_rx => {
                kill_process(child, script.down_signal, script.timeout_kill).await?;
                logger_stop.send(()).ok();
                logger.await??;
                return Ok(None);
            }
            signal = signal_wait() => {
                info!("received signal {}", signal.as_str());
                kill_process(child, script.down_signal, script.timeout_kill).await?;
                logger_stop.send(()).ok();
                logger.await??;
                return Ok(None);
            }
        };

        if let Some(r) = running {
            return Ok(Some(r));
        }
        // else: loop and retry
    }
}

pub async fn supervise_long_lived_process(
    longrun: Longrun,
    mut stop_rx: oneshot::Receiver<()>,
) -> Result<()> {
    let mut conn = AsyncConnection::new_host_address().await?;

    loop {
        let running = match try_start_process(&longrun, &mut stop_rx).await? {
            Some(r) => r,
            None => break,
        };

        conn.send_request(Request::ServiceIsUp(longrun.name.clone(), true))
            .await
            .context("error communicating with svc")?
            .context("ServiceIsUp request failed")?;

        let RunningScript { mut child, logger, logger_stop } = running;

        // Wait for: process exit naturally, per-service stop, or system signal
        let should_stop = select! {
            exit_status = child.wait() => {
                let status = exit_status.context("unable to wait on child process")?;
                warn!("process exited with {status}");
                false // restart it
            }
            _ = &mut stop_rx => {
                kill_process(child, longrun.run.down_signal, longrun.run.timeout_kill).await?;
                true
            }
            signal = signal_wait() => {
                info!("received signal {}", signal.as_str());
                kill_process(child, longrun.run.down_signal, longrun.run.timeout_kill).await?;
                true
            }
        };

        logger_stop.send(()).ok();
        logger.await??;

        conn.send_request(Request::ServiceIsUp(longrun.name.clone(), false))
            .await
            .context("error communicating with svc")?
            .context("ServiceIsUp request failed")?;

        if should_stop {
            break;
        }

        if let Some(finish) = &longrun.finish {
            let _ = run_short_lived_script(finish, &longrun.environment, signal_wait_fun()).await;
        }
    }

    Ok(())
}

#[cfg(test)]
mod test {
    use rinit_service::types::{
        Script,
        ScriptEnvironment,
        ScriptPrefix,
        ServiceOptions,
    };
    use tokio::sync::oneshot;

    use super::*;

    fn make_longrun(
        execute: &str,
        timeout_ms: u32,
    ) -> Longrun {
        let mut script = Script::new(ScriptPrefix::Bash, execute.to_string());
        script.timeout = timeout_ms;
        Longrun {
            name: "test".to_string(),
            run: script,
            finish: None,
            options: ServiceOptions::new(),
            environment: ScriptEnvironment::new(),
        }
    }

    #[tokio::test]
    async fn test_start_process() {
        // Process sleeps 10ms, timeout is 1ms → still running after timeout → Running
        let longrun = make_longrun("sleep 0.01", 1);
        let (_tx, mut stop_rx) = oneshot::channel::<()>();
        assert!(
            try_start_process(&longrun, &mut stop_rx)
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn test_start_process_failure() {
        // Process exits immediately, timeout is 50ms → dies before timeout → None
        let longrun = make_longrun("sleep 0", 50);
        let (_tx, mut stop_rx) = oneshot::channel::<()>();
        assert!(
            try_start_process(&longrun, &mut stop_rx)
                .await
                .unwrap()
                .is_none()
        );
    }
}
