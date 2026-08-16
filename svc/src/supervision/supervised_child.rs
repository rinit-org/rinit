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

pub fn is_supervised_pid(pid: i32) -> bool {
    SUPERVISED_PIDS.lock().unwrap().contains(&pid)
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
            SUPERVISED_PIDS.lock().unwrap().insert(pid);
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
            SUPERVISED_PIDS.lock().unwrap().remove(&pid);
        }
    }
}
