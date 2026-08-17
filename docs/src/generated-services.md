# Generated services

Some services aren't written by hand — rinit generates them at startup from other system
configuration, the same idea as systemd's generators, but without a general plugin mechanism:
each case is built in directly. There is currently one: `/etc/fstab`.

## fstab mounts

In root mode, `rsvc` reads `/etc/fstab` at every startup and generates one [Oneshot](service-files/oneshot.md)
mount service per auto-mountable entry, plus a [Bundle](service-files/bundle.md) named
`local-fs` containing all of them — so another service can `requires = local-fs` to wait on
every local filesystem, without knowing what's actually in `/etc/fstab`.

These are regenerated fresh on every startup and are **never written to the on-disk service
graph** — editing `/etc/fstab` and restarting `rsvc` is enough; there's no `rctl enable` step,
and removing an entry makes its generated service disappear on the next startup rather than
leaving a stale one behind.

### What gets generated, and what doesn't

An entry is skipped (not auto-mounted) if:

- its filesystem type is `swap`,
- its mount point is `none` or `/` (root is mounted by the kernel before rinit runs; a
  `remount` of `/` with different options isn't handled — a known gap, not an oversight), or
- its options contain `noauto`.

Every other entry becomes a service named `mnt-<mountpoint-with-slashes-replaced-by-dashes>`
(e.g. `/var/lib/docker` → `mnt-var-lib-docker`), whose start script is roughly:

```sh
mkdir -p <mountpoint> && mount -t <fstype> -o <options> <device> <mountpoint>
```

and whose stop script is `umount <mountpoint>`. If a mount point has a parent mount point also
present in `/etc/fstab` (e.g. `/var/lib/docker` under `/var`), the child service `requires`
the parent, so mounts come up in the right order.

### Duplicate mount points

Unlike systemd — where two `/etc/fstab` entries for the same mount point produce two
colliding, ambiguous `.mount` units — rinit resolves this explicitly: **the last entry for a
given mount point wins**. This makes appending an override line to `/etc/fstab` a supported
way to change a mount, not a conflict to avoid.

```
/dev/sda1  /data  ext4  defaults      0 2
/dev/sdb1  /data  xfs   noatime       0 2
```

Only the second line takes effect for `/data`.
