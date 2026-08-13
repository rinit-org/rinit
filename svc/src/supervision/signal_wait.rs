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
    let mut sigint = signal(SignalKind::interrupt())
        .expect("failed to register SIGINT handler");
    let mut sigterm = signal(SignalKind::terminate())
        .expect("failed to register SIGTERM handler");
    select! {
        _ = sigint.recv() => Signal::SIGINT,
        _ = sigterm.recv() => Signal::SIGTERM,
    }
}
