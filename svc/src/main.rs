pub mod live_service;
pub mod live_service_graph;
pub mod request_handler;
pub mod supervision;
pub mod system_init;

use std::{
    cell::RefCell,
    os::unix::fs::PermissionsExt,
    path::{
        Path,
        PathBuf,
    },
    rc::Rc,
};

use eyre::{
    WrapErr,
    Result,
};
use flexi_logger::{
    writers::FileLogWriter,
    Cleanup,
    Criterion,
    FileSpec,
    Naming,
    WriteMode,
};
use lexopt::prelude::{
    Long,
    Short,
};
use live_service_graph::LiveServiceGraph;
use nix::{
    sys::{
        reboot::{
            reboot,
            RebootMode,
        },
        wait::{
            waitid,
            waitpid,
            Id,
            WaitPidFlag,
            WaitStatus,
        },
    },
    unistd::{
        getpid,
        setpgid,
        Pid,
    },
};
use request_handler::{
    RequestHandler,
    ShutdownKind,
};
use rinit_ipc::Request;
use rinit_service::{
    dirs::Dirs,
    types::RunLevel,
};
use supervision::signal_wait;
use tokio::{
    fs,
    net::UnixListener,
    select,
    signal::unix::{
        signal,
        SignalKind,
    },
    task::{
        self,
        spawn_local,
    },
};
use tracing::{
    debug,
    error,
    info,
    metadata::LevelFilter,
};
use tracing_subscriber::FmtSubscriber;

struct Args {
    config: Option<PathBuf>,
    verbosity: u8,
}

fn parse_args() -> Result<Args, lexopt::Error> {
    let mut config: Option<PathBuf> = None;
    let mut parser = lexopt::Parser::from_env();
    // 0 => Error
    // 1 => Warn
    // 2 => Info
    // 3 => Debug
    // 4 => Trace
    let mut verbosity = 2;
    while let Some(arg) = parser.next()? {
        match arg {
            Short('c') | Long("config") => {
                config = Some(PathBuf::from(parser.value()?));
            }
            Short('h') | Long("help") => {
                println!(
                    "Usage: rsvc [-c|--config=CONFIG] [-q|--quiet] [-v|--verbose]\n\n\
                     Options:\n  \
                     -c, --config=CONFIG  Path to the rinit configuration directory\n  \
                     -q, --quiet          Lower log verbosity to warnings and errors only\n  \
                     -v, --verbose        Raise log verbosity to debug\n  \
                     -h, --help           Print this message"
                );
                std::process::exit(0);
            }
            Short('q') | Long("quiet") => {
                // quiet set it to Warn
                verbosity = 1;
            }
            Short('v') | Long("verbose") => {
                // verbose set it to Debug
                verbosity = 3;
            }
            _ => return Err(arg.unexpected()),
        }
    }

    Ok(Args { config, verbosity })
}

/// Reap zombie children, called from the SIGCHLD handler.
///
/// Uses WNOHANG so it never blocks. Only relevant when running as PID 1 since
/// the kernel reparents all orphaned processes to PID 1.
///
/// Supervised service processes must NOT be reaped here: tokio's
/// `Child::wait` concurrently calls waitpid on them, and stealing their exit
/// status would make the supervisor fail with ECHILD and lose the status.
/// Zombies are therefore peeked at with WNOWAIT first and only reaped when
/// they aren't supervised.
fn reap_zombies() {
    loop {
        match waitid(
            Id::All,
            WaitPidFlag::WEXITED | WaitPidFlag::WNOHANG | WaitPidFlag::WNOWAIT,
        ) {
            Ok(WaitStatus::StillAlive) | Err(_) => break,
            Ok(status) => {
                let Some(pid) = status.pid() else {
                    break;
                };
                if supervision::is_supervised_pid(pid.as_raw()) {
                    // Leave it for the supervisor's Child::wait. waitid
                    // returns an arbitrary zombie, so we can't look past
                    // this one; anything queued behind it is reaped on the
                    // next SIGCHLD.
                    break;
                }
                let _ = waitpid(pid, Some(WaitPidFlag::WNOHANG));
            }
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args = match parse_args() {
        Ok(args) => args,
        Err(e) => {
            eprintln!("{e}");
            eprintln!("Try 'rsvc --help' for more information.");
            std::process::exit(2);
        }
    };
    let config = Dirs::new(args.config)?;

    // Setup logging
    let (file_writer, _fw_handle) = FileLogWriter::builder(
        FileSpec::default()
            .directory(&config.logdir)
            .basename("rinit"),
    )
    .rotate(
        Criterion::Size(1024 * 512),
        Naming::Numbers,
        Cleanup::KeepCompressedFiles(5),
    )
    .append()
    .write_mode(WriteMode::Async)
    .try_build_with_handle()
    .context("failed to initialize file log writer")?;

    let subscriber_builder = FmtSubscriber::builder()
        .with_writer(move || file_writer.clone())
        .with_max_level(match args.verbosity {
            0 => LevelFilter::ERROR,
            1 => LevelFilter::WARN,
            2 => LevelFilter::INFO,
            3.. => LevelFilter::DEBUG,
        });

    // Get ready to trace
    tracing::subscriber::set_global_default(subscriber_builder.finish())
        .context("failed to set the default tracing subscriber")?;

    // When running as PID 1, mount essential filesystems and set hostname
    if getpid() == Pid::from_raw(1) {
        system_init::mount_essential_filesystems();
        system_init::apply_hostname();
    }

    // Create its own process group
    setpgid(Pid::from_raw(0), Pid::from_raw(0))?;

    let local = task::LocalSet::new();
    let live_graph = LiveServiceGraph::new(config)?;
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<ShutdownKind>();

    // Setup socket listener
    let socket_path = Path::new(rinit_ipc::get_host_address());
    if let Some(socket_dir) = socket_path.parent() {
        fs::create_dir_all(socket_dir)
            .await
            .with_context(|| format!("failed to create directory {socket_dir:?} for the rinit socket"))?;
        // Unix socket permission bits are not reliably enforced by the
        // kernel for connect(2) (historically ignored on Linux); the actual
        // access boundary is directory search permission. Lock the socket's
        // directory down so only its owner (root in system mode, the
        // invoking user in user mode) can reach the socket at all, rather
        // than relying on umask-derived defaults which are typically
        // world-searchable (0755).
        fs::set_permissions(socket_dir, std::fs::Permissions::from_mode(0o700))
            .await
            .with_context(|| format!("failed to restrict permissions on {socket_dir:?}"))?;
    }

    let listener = Rc::new(
        UnixListener::bind(rinit_ipc::get_host_address()).with_context(|| {
            format!(
                "rinit is already running or didn't exit properly. Delete {:?} if needed",
                rinit_ipc::get_host_address()
            )
        })?,
    );
    local
        .run_until(async move {
            // Spawn SIGCHLD reaper only when running as PID 1.
            // The kernel reparents all orphaned processes to PID 1, which must
            // reap them to prevent zombie accumulation.
            if getpid() == Pid::from_raw(1) {
                spawn_local(async move {
                    let mut sigchld = match signal(SignalKind::child()) {
                        Ok(sigchld) => sigchld,
                        Err(err) => {
                            // Without this handler orphaned children become
                            // permanent zombies (a slow leak, not a crash);
                            // that beats taking PID 1 down over a signal
                            // registration failure.
                            error!("failed to register SIGCHLD handler: {err}; zombie processes will not be reaped");
                            return;
                        }
                    };
                    loop {
                        sigchld.recv().await;
                        reap_zombies();
                    }
                });
            }

            info!("Starting rinit.");
            let handler = Rc::new(RequestHandler::new(live_graph, shutdown_tx));
            let handles = Rc::new(RefCell::new(Vec::new()));

            let handler_clone = handler.clone();
            let handles_clone = handles.clone();
            let listener_clone = listener.clone();
            let request_handler_future = spawn_local(async move {
                let handler = handler_clone;
                let handles = handles_clone;
                let listener = listener_clone;
                loop {
                    let conn = listener.accept().await;
                    let stream = match conn {
                        Ok((stream, _addr)) => stream,
                        Err(err) => {
                            error!("error while accepting a new connection: {err}");
                            return;
                        }
                    };
                    let handler = handler.clone();
                    // Drop handles for connections that have already finished
                    // before growing the vec: otherwise a long-running daemon
                    // fielding many short-lived rctl invocations accumulates
                    // one JoinHandle per connection for as long as it runs.
                    handles.borrow_mut().retain(|h: &task::JoinHandle<()>| !h.is_finished());
                    handles.borrow_mut().push(task::spawn_local(async move {
                        if let Err(err) = handler.handle_stream(stream, false).await {
                            error!("{err}");
                        }
                    }));
                }
            });

            info!("Starting boot services.");
            if let Err(err) = handler
                .handle_request(Request::StartAllServices(RunLevel::Boot))
                .await
            {
                error!("{err}");
            }

            info!("Starting services.");
            if let Err(err) = handler
                .handle_request(Request::StartAllServices(RunLevel::Default))
                .await
            {
                error!("{err}");
            }

            info!("Startup completed.");

            let shutdown_kind: Option<ShutdownKind> = select! {
                signal = signal_wait() => {
                    debug!("received signal {signal}");
                    None
                }
                kind = shutdown_rx => {
                    debug!("shutdown requested via IPC");
                    kind.ok()
                }
            };

            // Stop listening for requests by cancelling the future. Dropping the
            // JoinHandle does NOT abort the task (it just detaches it), so the
            // first accept loop would otherwise keep running forever, racing the
            // second one below over the same listener and letting connections
            // be handled via handle_request (non-shutdown path) instead of
            // handle_request_shutdown.
            request_handler_future.abort();

            let handler_clone = handler.clone();
            let handles_clone = handles.clone();
            let request_handler_future = spawn_local(async move {
                let handler = handler_clone;
                let handles = handles_clone;
                loop {
                    let conn = listener.accept().await;
                    let stream = match conn {
                        Ok((stream, _addr)) => stream,
                        Err(err) => {
                            error!("error while accepting a new connection: {err}");
                            return;
                        }
                    };
                    let handler = handler.clone();
                    handles.borrow_mut().retain(|h: &task::JoinHandle<()>| !h.is_finished());
                    handles.borrow_mut().push(task::spawn_local(async move {
                        if let Err(err) = handler.handle_stream(stream, true).await {
                            error!("{err}");
                        }
                    }));
                }
            });

            // while let Some(handle) = handles.borrow_mut().pop() {
            //     let res: Result<(), JoinError> = handle.await;
            //     res.unwrap();
            // }
            debug!("awaited on all futures");

            info!("Stopping services");
            if let Err(err) = handler
                .handle_request(Request::StopAllServices(RunLevel::Default))
                .await
            {
                error!("{err}");
            }

            info!("Stopping boot services");
            if let Err(err) = handler
                .handle_request(Request::StopAllServices(RunLevel::Boot))
                .await
            {
                error!("{err}");
            }
            info!("Service shutdown completed.");
            loop {
                let handle = handles.borrow_mut().pop();
                let Some(handle) = handle else {
                    break;
                };
                if let Err(err) = handle.await {
                    error!("connection handler task failed: {err}");
                }
            }
            debug!("awaited on all futures");

            drop(request_handler_future);

            match shutdown_kind {
                // reboot(2)/RB_POWER_OFF affect the whole physical machine,
                // not just this rinit instance: only actually invoke them as
                // real PID 1. A root-but-not-PID-1 rsvc (e.g. under another
                // init, or a stray test instance) must not reboot the host
                // just because someone pointed rctl at its socket.
                Some(ShutdownKind::Reboot) if getpid() == Pid::from_raw(1) => {
                    info!("Rebooting system.");
                    // reboot(2) only ever returns on failure
                    let e = reboot(RebootMode::RB_AUTOBOOT).unwrap_err();
                    error!("reboot failed: {e}");
                }
                Some(ShutdownKind::Reboot) => {
                    error!("refusing to reboot: this rinit instance is not PID 1");
                }
                Some(ShutdownKind::Poweroff) if getpid() == Pid::from_raw(1) => {
                    info!("Powering off system.");
                    let e = reboot(RebootMode::RB_POWER_OFF).unwrap_err();
                    error!("poweroff failed: {e}");
                }
                Some(ShutdownKind::Poweroff) => {
                    error!("refusing to power off: this rinit instance is not PID 1");
                }
                Some(ShutdownKind::SoftReboot) => {
                    info!("Performing soft reboot.");
                    // execve replaces this process image and, on success,
                    // never returns here: the socket cleanup below would
                    // never run, and the re-exec'd instance would then fail
                    // to bind a socket that's still sitting on disk. Remove
                    // it here, before the point of no return.
                    if let Err(err) = std::fs::remove_file(rinit_ipc::get_host_address()) {
                        error!("failed to remove socket file before soft reboot: {err}");
                    }
                    let exe = std::ffi::CString::new("/proc/self/exe").unwrap();
                    let args: Vec<std::ffi::CString> = std::env::args()
                        .filter_map(|a| std::ffi::CString::new(a).ok())
                        .collect();
                    let env: Vec<std::ffi::CString> = std::env::vars()
                        .filter_map(|(k, v)| std::ffi::CString::new(format!("{k}={v}")).ok())
                        .collect();
                    // execve only ever returns on failure
                    let e = nix::unistd::execve(&exe, &args, &env)
                        .unwrap_err();
                    error!("soft reboot (execve) failed: {e}");
                }
                None => {
                    // Normal signal-triggered exit; just clean up and exit
                }
            }
        })
        .await;

    if let Err(err) = fs::remove_file(rinit_ipc::get_host_address()).await {
        // Already removed (SoftReboot's execve failed after cleaning it up,
        // or a race with another cleanup) — not worth logging as an error.
        if err.kind() != std::io::ErrorKind::NotFound {
            error!("failed to remove socket file: {err}");
        }
    }

    Ok(())
}
