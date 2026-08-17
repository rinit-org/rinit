use std::{
    future::Future,
    pin::Pin,
};

use nix::sys::signal::Signal;
use tokio::{
    select,
    signal::unix::{
        signal,
        SignalKind,
    },
    task::JoinError,
};

pub type WaitFn = Pin<Box<dyn Future<Output = Result<Signal, JoinError>> + Unpin>>;

pub fn signal_wait_fun() -> Box<dyn FnMut() -> WaitFn> {
    Box::new(|| Box::pin(tokio::spawn(signal_wait())))
}

/// Wait for SIGINT or SIGTERM, creating independent signal handlers per call.
///
/// Each invocation registers its own handlers so that concurrent supervision
/// tasks all receive the signal without competing over a shared mutex.
pub async fn signal_wait() -> Signal {
    // Create per-call signal handlers. All instances across tasks are
    // independently notified when the OS delivers the signal.
    let sigint = signal(SignalKind::interrupt());
    let sigterm = signal(SignalKind::terminate());
    let (mut sigint, mut sigterm) = match (sigint, sigterm) {
        (Ok(sigint), Ok(sigterm)) => (sigint, sigterm),
        (sigint, sigterm) => {
            // Registration can fail under fd exhaustion; this runs on the
            // per-service-start hot path, so it must degrade instead of
            // taking PID 1 down. The caller just won't observe a shutdown
            // signal for this particular wait, which only delays a clean
            // stop of the affected service rather than crashing the whole
            // supervisor.
            if let Err(err) = &sigint {
                tracing::error!("failed to register SIGINT handler: {err}");
            }
            if let Err(err) = &sigterm {
                tracing::error!("failed to register SIGTERM handler: {err}");
            }
            std::future::pending::<()>().await;
            unreachable!("pending future never resolves");
        }
    };
    select! {
        _ = sigint.recv() => Signal::SIGINT,
        _ = sigterm.recv() => Signal::SIGTERM,
    }
}
