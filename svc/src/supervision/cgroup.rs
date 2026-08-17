//! cgroup v2 delegation: give each service its own leaf cgroup under
//! `rinit.slice`, apply its resource controls, and move its process into it
//! before exec.
//!
//! Works whether rinit is PID 1 (root of the unified hierarchy) or a user
//! instance running inside a cgroup already delegated to it (e.g. by
//! `systemd --user` or `user@<uid>.service`): both cases are handled by
//! resolving rinit's own cgroup from `/proc/self/cgroup` and nesting
//! `rinit.slice` under it. If cgroup v2 isn't mounted, or the calling
//! process' own cgroup isn't writable (no delegation), cgroup support is
//! silently disabled rather than failing service startup.

use std::{
    fs,
    io,
    path::{
        Path,
        PathBuf,
    },
    sync::OnceLock,
};

use rinit_service::types::CGroupSettings;
use tracing::warn;

const CGROUP_MOUNT: &str = "/sys/fs/cgroup";
const RINIT_SLICE: &str = "rinit.slice";
/// Controllers rinit knows how to configure. Only ones actually listed in a
/// cgroup's own `cgroup.controllers` (i.e. available/delegated) are enabled.
const CONTROLLERS: &[&str] = &["cpu", "memory", "pids", "io"];

fn root() -> &'static Option<PathBuf> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| match detect_root() {
        Ok(root) => Some(root),
        Err(err) => {
            warn!("cgroup v2 delegation unavailable, resource controls will be ignored: {err}");
            None
        }
    })
}

/// The `0::<path>` line from `/proc/self/cgroup` is this process' cgroup
/// v2 path, relative to the unified hierarchy's mount point.
fn own_relative_cgroup() -> io::Result<PathBuf> {
    let content = fs::read_to_string("/proc/self/cgroup")?;
    content
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(|path| PathBuf::from(path.trim_start_matches('/')))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no cgroup v2 entry in /proc/self/cgroup"))
}

/// Enable, in `dir/cgroup.subtree_control`, every controller from
/// `CONTROLLERS` that `dir/cgroup.controllers` says is actually available —
/// required for `dir`'s children to be able to use those controllers.
fn enable_controllers(dir: &Path) {
    let available = fs::read_to_string(dir.join("cgroup.controllers")).unwrap_or_default();
    let to_enable: Vec<&str> = CONTROLLERS
        .iter()
        .copied()
        .filter(|c| available.split_whitespace().any(|a| a == *c))
        .collect();
    if to_enable.is_empty() {
        return;
    }
    let value = to_enable.iter().map(|c| format!("+{c}")).collect::<Vec<_>>().join(" ");
    // Some controllers may already be enabled, or unavailable for
    // delegation-boundary reasons not visible in cgroup.controllers; either
    // way this is best-effort, not fatal.
    if let Err(err) = fs::write(dir.join("cgroup.subtree_control"), value) {
        warn!("failed to enable cgroup controllers under {}: {err}", dir.display());
    }
}

fn detect_root() -> io::Result<PathBuf> {
    if !Path::new(CGROUP_MOUNT).join("cgroup.controllers").exists() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "cgroup v2 unified hierarchy not mounted at /sys/fs/cgroup",
        ));
    }
    let base = Path::new(CGROUP_MOUNT).join(own_relative_cgroup()?);
    let slice = base.join(RINIT_SLICE);
    fs::create_dir_all(&slice)?;
    enable_controllers(&base);
    // So that per-service leaf cgroups created under `slice` can use them.
    enable_controllers(&slice);
    Ok(slice)
}

fn service_dir(name: &str) -> Option<PathBuf> {
    root().as_ref().map(|root| root.join(format!("{name}.service")))
}

fn fmt_limit(v: u64) -> String {
    if v == u64::MAX {
        "max".to_string()
    } else {
        v.to_string()
    }
}

fn write_control(
    dir: &Path,
    file: &str,
    value: String,
) {
    if let Err(err) = fs::write(dir.join(file), value) {
        warn!("failed to write {file} for cgroup {}: {err}", dir.display());
    }
}

fn apply_settings(
    dir: &Path,
    settings: &CGroupSettings,
) {
    if let Some(w) = settings.cpu_weight {
        write_control(dir, "cpu.weight", w.to_string());
    }
    if let Some(m) = settings.memory_max {
        write_control(dir, "memory.max", fmt_limit(m));
    }
    if let Some(m) = settings.memory_high {
        write_control(dir, "memory.high", fmt_limit(m));
    }
    if let Some(t) = settings.tasks_max {
        write_control(dir, "pids.max", fmt_limit(t));
    }
    if let Some(w) = settings.io_weight {
        write_control(dir, "io.weight", w.to_string());
    }
}

/// Create (idempotent across restarts) the cgroup for `name` and apply
/// `settings` to it. Returns `None` (skip cgroups for this exec) if cgroup
/// v2 delegation isn't available.
pub fn prepare_service_cgroup(
    name: &str,
    settings: &CGroupSettings,
) -> Option<PathBuf> {
    let dir = service_dir(name)?;
    if let Err(err) = fs::create_dir_all(&dir) {
        warn!("failed to create cgroup for {name}: {err}");
        return None;
    }
    apply_settings(&dir, settings);
    Some(dir)
}

/// Move the calling process into `dir`'s cgroup. Only a `write(2)` on an
/// already-open-able path, so it is safe to call from a `pre_exec` closure
/// (i.e. post-fork, pre-exec, single-threaded child).
pub fn join_self(dir: &Path) -> io::Result<()> {
    fs::write(dir.join("cgroup.procs"), std::process::id().to_string())
}

/// Best-effort removal of a service's cgroup once it's done for good.
/// `rmdir` only succeeds on an empty cgroup (no live processes, no
/// children), so this is a no-op — not an error — while anything is still
/// running in it.
pub fn cleanup_service_cgroup(name: &str) {
    if let Some(dir) = service_dir(name) {
        let _ = fs::remove_dir(dir);
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn fmt_limit_maps_max_sentinel() {
        assert_eq!(fmt_limit(u64::MAX), "max");
        assert_eq!(fmt_limit(1024), "1024");
    }

    #[test]
    fn own_relative_cgroup_parses_proc_self() {
        // /proc/self/cgroup always has a `0::` line on a cgroup v2 system;
        // just verify it parses without panicking and strips the leading
        // slash consistently with how it's joined onto CGROUP_MOUNT.
        if let Ok(path) = own_relative_cgroup() {
            assert!(!path.to_string_lossy().starts_with('/'));
        }
    }

    #[test]
    fn prepare_service_cgroup_degrades_gracefully() {
        // In sandboxed/CI environments rinit's own cgroup is frequently not
        // delegated (not writable); prepare_service_cgroup must return None
        // rather than propagate an error in that case.
        let settings = CGroupSettings::default();
        // Either branch is acceptable: this just exercises the code path
        // without asserting a specific environment's cgroup availability.
        let _ = prepare_service_cgroup("rinit-cgroup-test-unavailable", &settings);
    }
}
