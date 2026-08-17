use std::{
    os::unix::io::RawFd,
    time::Duration,
};

use eyre::{
    WrapErr,
    Result,
};
use rinit_ipc::{
    AsyncConnection,
    Request,
};
use rinit_service::types::Longrun;
use tokio::{
    net::UnixDatagram,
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
    cleanup_service_cgroup,
    exec_script,
    kill_process,
    listen_socket_names,
    log_output,
    open_listen_sockets,
    run_short_lived_script,
    SupervisedChild,
    signal_wait::{
        signal_wait,
        signal_wait_fun,
    },
    OpenSocket,
};

struct RunningScript {
    child: SupervisedChild,
    logger: JoinHandle<Result<()>>,
    logger_stop: oneshot::Sender<()>,
}

/// Receive datagrams on `sock` until one contains a `READY=1` line.
async fn wait_for_ready(sock: &UnixDatagram) -> Result<()> {
    let mut buf = [0u8; 4096];
    loop {
        let n = sock.recv(&mut buf).await.context("notify socket recv failed")?;
        let msg = std::str::from_utf8(&buf[..n]).unwrap_or("");
        if msg.lines().any(|l| l == "READY=1") {
            return Ok(());
        }
    }
}

/// How long to wait for `READY=1` on the notify socket before giving up and
/// retrying. `notify`'s value is the number of seconds to wait; 0 (or the
/// field being merely present with no override intent) falls back to the
/// script's generic millisecond `timeout`, which defaults to 3s and is
/// usually too short for a real daemon doing sd_notify readiness signalling.
fn notify_timeout(
    script: &rinit_service::types::Script,
    script_timeout: Duration,
) -> Duration {
    script
        .notify
        .filter(|&seconds| seconds > 0)
        .map_or(script_timeout, |seconds| Duration::from_secs(seconds as u64))
}

/// Try to start the longrun process, retrying up to max_deaths times.
///
/// If `notify_socket` is provided, waits for `READY=1` on the socket instead
/// of using the timeout-based approach.
async fn try_start_process(
    longrun: &Longrun,
    stop_rx: &mut oneshot::Receiver<()>,
    notify_socket: Option<&UnixDatagram>,
    notify_socket_path: Option<&str>,
    listen_fds: &[RawFd],
    listen_names: &[String],
) -> Result<Option<RunningScript>> {
    let script = &longrun.run;
    let script_timeout = Duration::from_millis(script.timeout as u64);
    let notify_timeout = notify_timeout(script, script_timeout);
    let mut time_tried = 0u8;

    loop {
        let notify_env_storage;
        let extra_env: &[(&str, &str)] = match notify_socket_path {
            Some(path) => {
                notify_env_storage = [("NOTIFY_SOCKET", path)];
                &notify_env_storage
            }
            None => &[],
        };
        let mut child = exec_script(&longrun.name, script, &longrun.environment, extra_env, listen_fds, listen_names)
            .await
            .context("unable to execute script")?;
        let (logger_stop, logger_rx) = oneshot::channel();
        let logger = tokio::task::spawn(log_output(
            longrun.name.clone(),
            child.stdout.take().unwrap(),
            child.stderr.take().unwrap(),
            logger_rx,
        ));

        let running = if let Some(sock) = notify_socket {
            // sd_notify path: wait for READY=1 within timeout
            select! {
                exit_status = child.wait() => {
                    let status = exit_status.context("unable to call wait on child")?;
                    warn!("process exited with {status} before sending READY=1");
                    logger_stop.send(()).ok();
                    logger.await??;
                    time_tried += 1;
                    if time_tried >= longrun.run.max_deaths {
                        return Ok(None);
                    }
                    if let Some(finish) = &longrun.finish {
                        if let Err(err) = run_short_lived_script(&longrun.name, finish, &longrun.environment, signal_wait_fun()).await {
                            warn!("finish script for {} failed: {err}", longrun.name);
                        }
                    }
                    None
                }
                ready = timeout(notify_timeout, wait_for_ready(sock)) => {
                    match ready {
                        Ok(Ok(())) => Some(RunningScript { child, logger, logger_stop }),
                        Ok(Err(e)) => return Err(e).context("notify socket error"),
                        Err(_) => {
                            // Timeout: no READY=1 received — kill and retry
                            kill_process(child, script.down_signal, script.timeout_kill).await?;
                            logger_stop.send(()).ok();
                            logger.await??;
                            time_tried += 1;
                            if time_tried >= longrun.run.max_deaths {
                                return Ok(None);
                            }
                            None
                        }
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
            }
        } else {
            // Timeout-based readiness: if the process lives past `timeout` ms it's up
            select! {
                timeout_res = timeout(script_timeout, child.wait()) => {
                    if let Ok(exit_status) = timeout_res {
                        let status = exit_status.context("unable to call wait on child")?;
                        warn!("process exited with {status}");
                        logger_stop.send(()).ok();
                        logger.await??;
                        time_tried += 1;
                        if time_tried >= longrun.run.max_deaths {
                            return Ok(None);
                        }
                        if let Some(finish) = &longrun.finish {
                            if let Err(err) = run_short_lived_script(&longrun.name, finish, &longrun.environment, signal_wait_fun()).await {
                                warn!("finish script for {} failed: {err}", longrun.name);
                            }
                        }
                        None
                    } else {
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
            }
        };

        if let Some(r) = running {
            return Ok(Some(r));
        }
        // else: loop and retry
    }
}

/// Return the directory used for notify sockets.
fn notify_socket_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(rinit_ipc::get_host_address())
        .parent()
        .map(|p| p.join("notify"))
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp/rinit-notify"))
}

pub async fn supervise_long_lived_process(
    longrun: Longrun,
    mut stop_rx: oneshot::Receiver<()>,
) -> Result<()> {
    // Open (and, for stream sockets, start listening on) every socket
    // declared for this service, once, before the first start attempt. Kept
    // alive for the lifetime of this supervision session (i.e. across
    // restarts) so connections/datagrams that arrive while the process is
    // (re)starting are queued by the kernel instead of refused.
    let open_sockets: Vec<OpenSocket> = open_listen_sockets(&longrun.sockets)
        .context("unable to open listen sockets")?;
    let listen_fds: Vec<RawFd> = open_sockets.iter().map(OpenSocket::as_raw_fd).collect();
    let listen_names = listen_socket_names(&longrun.sockets);

    // Set up sd_notify socket if requested
    let (notify_socket, notify_socket_path): (Option<UnixDatagram>, Option<String>) =
        if longrun.run.notify.is_some() {
            let notify_dir = notify_socket_dir();
            let _ = std::fs::create_dir_all(&notify_dir);
            let path = notify_dir
                .join(format!("{}.notify.sock", longrun.name))
                .to_string_lossy()
                .into_owned();
            // Remove stale socket if any
            let _ = std::fs::remove_file(&path);
            let sock = UnixDatagram::bind(&path)
                .with_context(|| format!("failed to bind notify socket at {path}"))?;
            (Some(sock), Some(path))
        } else {
            (None, None)
        };

    let mut conn = AsyncConnection::new_host_address().await?;

    loop {
        let running = match try_start_process(
            &longrun,
            &mut stop_rx,
            notify_socket.as_ref(),
            notify_socket_path.as_deref(),
            &listen_fds,
            &listen_names,
        )
        .await?
        {
            Some(r) => r,
            None => break,
        };

        conn.send_request(Request::ServiceIsUp(longrun.name.clone(), true))
            .await
            .context("error communicating with svc")?
            .context("ServiceIsUp request failed")?;

        let RunningScript { mut child, logger, logger_stop } = running;

        let should_stop = select! {
            exit_status = child.wait() => {
                let status = exit_status.context("unable to wait on child process")?;
                warn!("process exited with {status}");
                false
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
            if let Err(err) = run_short_lived_script(&longrun.name, finish, &longrun.environment, signal_wait_fun()).await {
                warn!("finish script for {} failed: {err}", longrun.name);
            }
        }
    }

    // Cleanup notify socket
    if let Some(path) = notify_socket_path {
        let _ = std::fs::remove_file(&path);
    }
    // The longrun is stopped for good (not just between restarts): tear down
    // its cgroup rather than leave an empty leftover directory behind.
    cleanup_service_cgroup(&longrun.name);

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

    #[test]
    fn notify_timeout_uses_seconds_value() {
        let mut script = Script::new(ScriptPrefix::Bash, "true".to_string());
        script.timeout = 3000;
        script.notify = Some(30);
        assert_eq!(
            notify_timeout(&script, Duration::from_millis(script.timeout as u64)),
            Duration::from_secs(30)
        );
    }

    #[test]
    fn notify_timeout_zero_falls_back_to_script_timeout() {
        let mut script = Script::new(ScriptPrefix::Bash, "true".to_string());
        script.timeout = 3000;
        script.notify = Some(0);
        assert_eq!(
            notify_timeout(&script, Duration::from_millis(script.timeout as u64)),
            Duration::from_millis(3000)
        );
    }

    #[test]
    fn notify_timeout_absent_falls_back_to_script_timeout() {
        let mut script = Script::new(ScriptPrefix::Bash, "true".to_string());
        script.timeout = 3000;
        assert_eq!(
            notify_timeout(&script, Duration::from_millis(script.timeout as u64)),
            Duration::from_millis(3000)
        );
    }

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
            sockets: Vec::new(),
        }
    }

    #[tokio::test]
    async fn test_start_process() {
        // Process sleeps 10s, timeout is 1ms → still running after timeout → Running
        let longrun = make_longrun("sleep 10", 1);
        let (_tx, mut stop_rx) = oneshot::channel::<()>();
        let running = try_start_process(&longrun, &mut stop_rx, None, None, &[], &[])
            .await
            .unwrap();
        assert!(running.is_some());
        // Don't leave the sleep behind
        let _ = kill_process(running.unwrap().child, libc::SIGTERM, 100).await;
    }

    #[tokio::test]
    async fn test_start_process_failure() {
        // The process exits immediately; the generous timeout keeps the test
        // deterministic even when a loaded machine makes spawning slow
        let longrun = make_longrun("exit 1", 10000);
        let (_tx, mut stop_rx) = oneshot::channel::<()>();
        assert!(
            try_start_process(&longrun, &mut stop_rx, None, None, &[], &[])
                .await
                .unwrap()
                .is_none()
        );
    }
}
