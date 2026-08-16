# Longrun

A `longrun` service is a supervised daemon: rinit starts it, watches it, and restarts it (up
to `max_deaths` times, see [Script](script.md)) while it is enabled.

```
name = my-daemon
type = longrun

[run]
prefix = path
execute = (
    /usr/bin/my-daemon --foreground
)

[finish]
prefix = bash
execute = (
    rm -f /run/my-daemon.sock
)

[options]
dependencies = [ network ]
autostart = yes

[env]
RUST_LOG = "info"

[sockets]
listen-stream = [ 8080 /run/my-daemon.sock ]
```

## Sections

| Section | Required | Content |
|---|---|---|
| `[run]` | yes | The [Script](script.md) that is started and supervised. |
| `[finish]` | no | A [Script](script.md) run once after `[run]` exits, e.g. to clean up. |
| `[options]` | no | Same keys as [Oneshot's `[options]`](oneshot.md#options). |
| `[env]` | no | See [Environment](environment.md). |
| `[sockets]` | no | Sockets opened by rinit and passed to the process. See [Listening sockets](sockets.md). |

A file with no `[run]` section fails to parse.
