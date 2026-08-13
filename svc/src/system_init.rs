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
}

const ESSENTIAL_MOUNTS: &[Mount] = &[
    Mount { source: "proc",     target: "/proc", fstype: "proc"     },
    Mount { source: "sysfs",    target: "/sys",  fstype: "sysfs"    },
    Mount { source: "devtmpfs", target: "/dev",  fstype: "devtmpfs" },
    Mount { source: "tmpfs",    target: "/run",  fstype: "tmpfs"    },
];

/// Mount the essential virtual filesystems required for a working system.
///
/// Errors are logged as warnings rather than being fatal — some may already be
/// mounted by the bootloader or kernel.
pub fn mount_essential_filesystems() {
    for m in ESSENTIAL_MOUNTS {
        if let Err(e) = mount(
            Some(m.source),
            m.target,
            Some(m.fstype),
            MsFlags::empty(),
            Option::<&str>::None,
        ) {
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
