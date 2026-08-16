# Oneshot

A `oneshot` service runs a script once — a mount, a symlink setup, a one-time migration — and
is done when the script exits successfully.

```
name = mount-tmp
type = oneshot

[start]
prefix = bash
execute = (
    mount -t tmpfs tmpfs /tmp
)

[stop]
prefix = bash
execute = (
    umount /tmp
)

[options]
dependencies = [ some-other-service ]
runlevel = boot
```

## Sections

| Section | Required | Content |
|---|---|---|
| `[start]` | yes | A [Script](script.md) run to bring the service up. |
| `[stop]` | no | A [Script](script.md) run to tear it back down. |
| `[options]` | no | See below. |
| `[env]` | no | See [Environment](environment.md). |

A file with no `[start]` section fails to parse.

## `[options]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `dependencies` | array | `[]` | Services that must be up before this one starts. Drives the dependency graph: enforced at build time (must exist, must share this service's runlevel) and at start time (this service waits for them and fails to start if any of them fails). |
| `requires` | array | `[]` | A hard dependency exactly like `dependencies` — same graph edges, same enforcement. Kept as a separate key purely so it can be spelled however reads best; there is no behavioral difference from `dependencies`, and a name can be listed under either (or split across both) without changing anything. |
| `requires-one` | array | `[]` | An alternative group: at least one of the listed services must come up before this one starts. Candidates are tried in the order written, using the first one that's already up or that starts successfully; a candidate that doesn't exist in the graph is skipped rather than treated as an error. Enforced at build time (at least one candidate must exist, and any that do must share this service's runlevel) and at start time (fails to start if none of them come up). |
| `autostart` | `yes`/`no` | `yes` | Whether enabling this service also marks it to start automatically. |
| `runlevel` | `boot`/`default` | `default` | `boot` services are meant to start before everything else (e.g. `dbus` before other user services); `default` is everything else. All dependencies of a service must share its runlevel. |
