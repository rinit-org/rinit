use std::{
    collections::HashSet,
    io,
    ops::{
        Deref,
        DerefMut,
    },
    process::Output,
    sync::{
        LazyLock,
        Mutex,
    },
};

use tokio::process::Child;

/// Pids of the children spawned and awaited by the supervision code.
///
/// When rinit runs as PID 1 its zombie reaper must not consume the exit
/// status of these processes: tokio's `Child::wait` is concurrently doing a
/// `waitpid` on them, and whoever calls `waitpid` first wins. The reaper
/// checks this registry and leaves supervised pids alone.
static SUPERVISED_PIDS: LazyLock<Mutex<HashSet<i32>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// Lock the registry, recovering from poisoning instead of panicking.
///
/// A panic while the lock was held elsewhere would already be a bug, but the
/// registry itself stays consistent (inserts/removes are infallible), so
/// there's no reason to let that poisoning cascade into a second panic here.
fn lock_supervised_pids() -> std::sync::MutexGuard<'static, HashSet<i32>> {
    SUPERVISED_PIDS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn is_supervised_pid(pid: i32) -> bool {
    lock_supervised_pids().contains(&pid)
}

/// A spawned child whose pid is registered as supervised for as long as this
/// wrapper is alive. Dereferences to [`tokio::process::Child`].
pub struct SupervisedChild {
    // Only None after into_parts consumed it
    child: Option<Child>,
    pid: Option<i32>,
}

impl SupervisedChild {
    pub fn new(child: Child) -> Self {
        let pid = child.id().map(|pid| pid as i32);
        if let Some(pid) = pid {
            lock_supervised_pids().insert(pid);
        }
        Self {
            child: Some(child),
            pid,
        }
    }

    pub async fn wait_with_output(mut self) -> io::Result<Output> {
        // The pid stays registered until self is dropped right after the
        // wait completes
        self.child.take().unwrap().wait_with_output().await
    }
}

impl Deref for SupervisedChild {
    type Target = Child;

    fn deref(&self) -> &Child {
        self.child.as_ref().unwrap()
    }
}

impl DerefMut for SupervisedChild {
    fn deref_mut(&mut self) -> &mut Child {
        self.child.as_mut().unwrap()
    }
}

impl Drop for SupervisedChild {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            lock_supervised_pids().remove(&pid);
        }
    }
}
