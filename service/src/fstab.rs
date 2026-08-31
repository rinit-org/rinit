//! `/etc/fstab` parsing and synthetic mount-service generation — rinit's
//! answer to systemd's `systemd-fstab-generator`, without a general
//! generator mechanism: this is the one built in, since it's the case that
//! actually matters in practice.
//!
//! Unlike systemd (where two fstab entries for the same mount point produce
//! two colliding `.mount` units), duplicate mount points here are resolved
//! explicitly: the last entry for a given mount point wins, so overriding a
//! mount by appending a later line to `/etc/fstab` is a supported way to
//! edit it, not a conflict.

use crate::types::{
    Bundle,
    BundleOptions,
    Oneshot,
    RunLevel,
    Script,
    ScriptEnvironment,
    ScriptPrefix,
    Service,
    ServiceOptions,
};

/// Name of the generated [`Bundle`] other services can `requires =` to wait
/// on every auto-mounted fstab entry, mirroring systemd's `local-fs.target`.
pub const LOCAL_FS_BUNDLE: &str = "local-fs";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FstabEntry {
    pub device: String,
    pub mountpoint: String,
    pub fstype: String,
    pub options: String,
}

/// Undo the octal escapes fstab(5) uses for whitespace/backslash in fields
/// (e.g. `\040` for a space in a mount point). These four are the only
/// escapes fstab-writing tools (e.g. `genfstab`, `blkid`) actually emit.
fn unescape_fstab_field(field: &str) -> String {
    field
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

/// Parse the contents of an `/etc/fstab`-style file. Blank lines and `#`
/// comments are skipped; lines with fewer than three fields are skipped
/// (malformed lines shouldn't take the whole system down). When a mount
/// point appears more than once, the last entry for it wins — its fields
/// replace the earlier entry's, in the earlier entry's position, so a later
/// override doesn't otherwise perturb dependency ordering below.
pub fn parse_fstab(content: &str) -> Vec<FstabEntry> {
    let mut entries: Vec<FstabEntry> = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let (Some(device), Some(mountpoint), Some(fstype)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let entry = FstabEntry {
            device: unescape_fstab_field(device),
            mountpoint: unescape_fstab_field(mountpoint),
            fstype: fstype.to_string(),
            options: fields.next().unwrap_or("defaults").to_string(),
        };
        match entries.iter_mut().find(|e| e.mountpoint == entry.mountpoint) {
            Some(existing) => *existing = entry,
            None => entries.push(entry),
        }
    }
    entries
}

/// Entries systemd's generator (and traditional `mount -a`) would also
/// leave alone: `noauto`, swap, and the pseudo mount point `none` (used by
/// swap entries), plus `/` and the virtual filesystems `mount_essential_filesystems`
/// (svc/src/system_init.rs) already mounts before rinit ever builds the graph
/// (`/proc`, `/sys`, `/dev`, `/run`) — generating a plain `mount` for any of
/// them would just fail with "already mounted"; remounting root or those
/// virtual filesystems with different options isn't handled here (documented
/// as a known gap, not invented).
const ALREADY_MOUNTED: &[&str] = &["/", "/proc", "/sys", "/dev", "/run"];

fn is_auto_mountable(entry: &FstabEntry) -> bool {
    entry.fstype != "swap"
        && entry.mountpoint != "none"
        && !ALREADY_MOUNTED.contains(&entry.mountpoint.as_str())
        && !entry.options.split(',').any(|opt| opt == "noauto")
}

fn service_name_for(mountpoint: &str) -> String {
    let trimmed = mountpoint.trim_matches('/');
    if trimmed.is_empty() {
        "mnt-root".to_string()
    } else {
        format!("mnt-{}", trimmed.replace('/', "-"))
    }
}

/// Among every other auto-mountable entry, the one with the longest mount
/// point that is a proper ancestor directory of `mountpoint` — i.e. the
/// mount that must come up first so this one has somewhere to attach to.
fn parent_mount<'a>(
    mountpoint: &str,
    entries: &'a [FstabEntry],
) -> Option<&'a FstabEntry> {
    entries
        .iter()
        .filter(|e| is_auto_mountable(e) && e.mountpoint != mountpoint)
        .filter(|e| mountpoint.starts_with(&format!("{}/", e.mountpoint)))
        .max_by_key(|e| e.mountpoint.len())
}

/// Turn parsed fstab entries into a [`Oneshot`] per auto-mountable entry
/// (ordered so a mount point's parent mount is required first) plus one
/// [`LOCAL_FS_BUNDLE`] [`Bundle`] listing all of them, so other services can
/// depend on "every local filesystem is mounted" as a single name. Returns
/// an empty vec if there's nothing to auto-mount.
pub fn generate_mount_services(entries: &[FstabEntry]) -> Vec<Service> {
    let mountable: Vec<&FstabEntry> = entries.iter().filter(|e| is_auto_mountable(e)).collect();
    if mountable.is_empty() {
        return Vec::new();
    }

    let mut services = Vec::with_capacity(mountable.len() + 1);
    let mut names = Vec::with_capacity(mountable.len());

    for entry in &mountable {
        let name = service_name_for(&entry.mountpoint);
        let dependencies = parent_mount(&entry.mountpoint, entries)
            .map(|parent| vec![service_name_for(&parent.mountpoint)])
            .unwrap_or_default();

        let mount_cmd = format!(
            "mkdir -p {mp} && mount -t {fstype} -o {options} {device} {mp}",
            mp = shell_words::quote(&entry.mountpoint),
            fstype = shell_words::quote(&entry.fstype),
            options = shell_words::quote(&entry.options),
            device = shell_words::quote(&entry.device),
        );
        let umount_cmd = format!("umount {}", shell_words::quote(&entry.mountpoint));

        services.push(Service::Oneshot(Oneshot {
            name: name.clone(),
            start: Script::new(ScriptPrefix::Sh, mount_cmd),
            stop: Some(Script::new(ScriptPrefix::Sh, umount_cmd)),
            options: ServiceOptions {
                dependencies,
                runlevel: RunLevel::Boot,
                ..ServiceOptions::new()
            },
            environment: ScriptEnvironment::new(),
        }));
        names.push(name);
    }

    services.push(Service::Bundle(Bundle {
        name: LOCAL_FS_BUNDLE.to_string(),
        options: BundleOptions {
            contents: names,
            runlevel: RunLevel::Boot,
        },
    }));

    services
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn parses_basic_entries() {
        let entries = parse_fstab(
            "# comment\n\
             \n\
             /dev/sda1 / ext4 defaults 0 1\n\
             UUID=abc /home ext4 defaults,noatime 0 2\n",
        );
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].mountpoint, "/home");
        assert_eq!(entries[1].options, "defaults,noatime");
    }

    #[test]
    fn missing_options_default_to_defaults() {
        let entries = parse_fstab("/dev/sda1 /data ext4\n");
        assert_eq!(entries[0].options, "defaults");
    }

    #[test]
    fn unescapes_octal_whitespace() {
        let entries = parse_fstab("/dev/sda1 /mnt/my\\040drive ext4 defaults 0 2\n");
        assert_eq!(entries[0].mountpoint, "/mnt/my drive");
    }

    #[test]
    fn duplicate_mountpoint_keeps_last_entry_in_first_entrys_position() {
        let entries = parse_fstab(
            "/dev/sda1 /data ext4 defaults 0 2\n\
             /dev/sdb1 /other ext4 defaults 0 2\n\
             /dev/sdc1 /data xfs noatime 0 2\n",
        );
        assert_eq!(entries.len(), 2);
        // The /data entry keeps its original (first) position...
        assert_eq!(entries[0].mountpoint, "/data");
        // ...but with the later entry's fields.
        assert_eq!(entries[0].device, "/dev/sdc1");
        assert_eq!(entries[0].fstype, "xfs");
    }

    #[test]
    fn skips_noauto_swap_none_and_root() {
        let entries = parse_fstab(
            "/dev/sda1 / ext4 defaults 0 1\n\
             /dev/sda2 none swap sw 0 0\n\
             /dev/sda3 /mnt/backup ext4 noauto 0 2\n\
             /dev/sda4 /data ext4 defaults 0 2\n",
        );
        let services = generate_mount_services(&entries);
        let names: Vec<&str> = services
            .iter()
            .map(|s| s.name())
            .collect();
        assert_eq!(names, vec!["mnt-data", LOCAL_FS_BUNDLE]);
    }

    #[test]
    fn skips_essential_virtual_filesystems() {
        let entries = parse_fstab(
            "proc /proc proc defaults 0 0\n\
             sysfs /sys sysfs defaults 0 0\n\
             devtmpfs /dev devtmpfs defaults 0 0\n\
             tmpfs /run tmpfs defaults,mode=0755 0 0\n\
             /dev/sda4 /data ext4 defaults 0 2\n",
        );
        let services = generate_mount_services(&entries);
        let names: Vec<&str> = services
            .iter()
            .map(|s| s.name())
            .collect();
        assert_eq!(names, vec!["mnt-data", LOCAL_FS_BUNDLE]);
    }

    #[test]
    fn nested_mount_depends_on_its_parent() {
        let entries = parse_fstab(
            "/dev/sda1 /var ext4 defaults 0 2\n\
             /dev/sda2 /var/lib/docker ext4 defaults 0 2\n\
             /dev/sda3 /home ext4 defaults 0 2\n",
        );
        let services = generate_mount_services(&entries);
        let docker = services
            .iter()
            .find(|s| s.name() == "mnt-var-lib-docker")
            .unwrap();
        assert_eq!(docker.dependencies(), vec!["mnt-var".to_string()]);

        let home = services.iter().find(|s| s.name() == "mnt-home").unwrap();
        assert!(home.dependencies().is_empty());

        let bundle = services
            .iter()
            .find(|s| s.name() == LOCAL_FS_BUNDLE)
            .unwrap();
        assert_eq!(
            bundle.dependencies(),
            vec!["mnt-var".to_string(), "mnt-var-lib-docker".to_string(), "mnt-home".to_string()]
        );
    }

    #[test]
    fn empty_fstab_generates_nothing() {
        assert!(generate_mount_services(&parse_fstab("")).is_empty());
    }

    #[test]
    fn mount_command_is_shell_quoted() {
        let entries = parse_fstab("/dev/sda1 /mnt/my\\040drive ext4 defaults 0 2\n");
        let services = generate_mount_services(&entries);
        let Service::Oneshot(oneshot) = &services[0] else {
            panic!("expected a Oneshot");
        };
        assert!(oneshot.start.execute.contains("'/mnt/my drive'"));
    }
}
