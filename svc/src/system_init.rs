use nix::mount::{
    mount,
    MsFlags,
};
use tracing::{
    info,
    warn,
};

struct Mount {
    source: &'static str,
    target: &'static str,
    fstype: &'static str,
    flags: MsFlags,
    data: Option<&'static str>,
}

const ESSENTIAL_MOUNTS: &[Mount] = &[
    Mount {
        source: "proc",
        target: "/proc",
        fstype: "proc",
        flags: MsFlags::MS_NOSUID.union(MsFlags::MS_NODEV).union(MsFlags::MS_NOEXEC),
        data: None,
    },
    Mount {
        source: "sysfs",
        target: "/sys",
        fstype: "sysfs",
        flags: MsFlags::MS_NOSUID.union(MsFlags::MS_NODEV).union(MsFlags::MS_NOEXEC),
        data: None,
    },
    // cgroup v2 must be mounted before any service starts: it's how cgroup
    // delegation (svc/src/supervision/cgroup.rs) finds the unified
    // hierarchy, and that detection result is cached for the whole rsvc
    // lifetime on first use.
    Mount {
        source: "cgroup2",
        target: "/sys/fs/cgroup",
        fstype: "cgroup2",
        flags: MsFlags::MS_NOSUID.union(MsFlags::MS_NODEV).union(MsFlags::MS_NOEXEC),
        data: None,
    },
    // devtmpfs hosts real device nodes (and occasionally helper programs),
    // so it isn't mounted nodev/noexec.
    Mount {
        source: "devtmpfs",
        target: "/dev",
        fstype: "devtmpfs",
        flags: MsFlags::MS_NOSUID,
        data: None,
    },
    // tmpfs defaults to mode 1777 (world-writable): /run holds
    // service-owned sockets and pid files that shouldn't be
    // creatable/removable by arbitrary local users.
    Mount {
        source: "tmpfs",
        target: "/run",
        fstype: "tmpfs",
        flags: MsFlags::MS_NOSUID.union(MsFlags::MS_NODEV),
        data: Some("mode=0755"),
    },
];

/// Mount the essential virtual filesystems required for a working system.
///
/// Errors are logged as warnings rather than being fatal — some may already be
/// mounted by the bootloader or kernel.
pub fn mount_essential_filesystems() {
    for m in ESSENTIAL_MOUNTS {
        if let Err(e) = mount(Some(m.source), m.target, Some(m.fstype), m.flags, m.data) {
            // EBUSY means it is already mounted; that is fine
            if e != nix::errno::Errno::EBUSY {
                warn!("failed to mount {}: {e}", m.target);
            }
        } else {
            info!("mounted {}", m.target);
        }
    }
}

/// Read `/etc/hostname` and apply it with sethostname(2).
pub fn apply_hostname() {
    let hostname = match std::fs::read_to_string("/etc/hostname") {
        Ok(h) => h.trim().to_string(),
        Err(_) => return,
    };
    if hostname.is_empty() {
        return;
    }
    match nix::unistd::sethostname(&hostname) {
        Ok(()) => info!("hostname set to {hostname}"),
        Err(e) => warn!("failed to set hostname: {e}"),
    }
}
