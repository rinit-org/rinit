# Script

A "script" is the unit rinit actually executes — the `[start]`/`[stop]` sections of a
[Oneshot](oneshot.md) and the `[run]`/`[finish]` sections of a [Longrun](longrun.md) are all
parsed the same way, documented here once.

```
[start]
prefix = bash
execute = (
    echo "hello, world"
)
timeout = 5000
timeout_kill = 3000
max_deaths = 3
down_signal = SIGTERM
user = www-data
group = www-data
working_directory = /var/lib/my-service
umask = 027
nice = 5
oom_score_adjust = -500
rlimit_nofile = 1024:4096
rlimit_nproc = 64
rlimit_core = 0
rlimit_as = infinity
cpu_weight = 100
memory_max = 536870912
tasks_max = 512
```

## Fields

| Key | Type | Default | Meaning |
|---|---|---|---|
| `prefix` | `bash`/`sh`/`path` | — (required) | How `execute` is run. See below. |
| `execute` | code block | — (required) | The command/script body. Always written as `execute = (` … `)`, never a single-line value — see [Service files](README.md#file-syntax). |
| `timeout` | milliseconds | `3000` | For a oneshot script: how long it may run before being considered failed. For a longrun's `[run]`: how long it must stay alive before being considered up. |
| `timeout_kill` | milliseconds | `3000` | How long to wait after `down_signal` is sent before the process is force-killed. |
| `max_deaths` | integer | `3` | How many times a longrun may die before it is considered permanently down. `0` disables retries. |
| `down_signal` | signal name | `SIGHUP` | Signal sent to stop the process. `SIGHUP` is the default because, unlike `SIGTERM`, shells forward it to their children as well — relevant since `bash`/`sh` scripts run through a shell. |
| `user` | username | — | Run as this user (via `setuid`-equivalent on the child). |
| `group` | group name | — | Run as this group. |
| `notify` | seconds (`0`-`255`) | — | Enables `sd_notify`-style readiness signalling for a longrun's `[run]` script (rinit creates a notify socket and exports `NOTIFY_SOCKET`). The value is how long rinit waits for `READY=1` before giving up and retrying (see `max_deaths`); `notify = 0` still enables the socket but falls back to `timeout` (in milliseconds) for that wait, same as before this field existed. |
| `working_directory` | path | — | `chdir` into this directory before exec. |
| `umask` | octal | — | Process umask, e.g. `027`. |
| `nice` | integer | — | Scheduling priority passed to `setpriority(2)`, `-20` (highest) to `19` (lowest). |
| `oom_score_adjust` | integer | — | Written to `/proc/self/oom_score_adj` before exec, `-1000` to `1000`. |
| `rlimit_nofile` | `soft[:hard]` | — | Max open file descriptors (`RLIMIT_NOFILE`). |
| `rlimit_nproc` | `soft[:hard]` | — | Max number of processes/threads (`RLIMIT_NPROC`). |
| `rlimit_core` | `soft[:hard]` | — | Max core dump size in bytes (`RLIMIT_CORE`); `0` disables core dumps. |
| `rlimit_as` | `soft[:hard]` | — | Max virtual address space size in bytes (`RLIMIT_AS`). |
| `cpu_weight` | `1`-`10000` | — | cgroup v2 `cpu.weight`: relative CPU share against sibling services, higher wins more. |
| `memory_max` | bytes or `infinity` | — | cgroup v2 `memory.max`: hard memory limit: OOM-kills processes in the cgroup that cross it. |
| `memory_high` | bytes or `infinity` | — | cgroup v2 `memory.high`: soft memory limit: throttles rather than kills. |
| `tasks_max` | integer or `infinity` | — | cgroup v2 `pids.max`: max number of tasks (processes/threads) the service may create. |
| `io_weight` | `1`-`10000` | — | cgroup v2 `io.weight`: relative I/O share against sibling services. |

All fields other than `prefix` and `execute` are optional and, when unset, simply don't touch
that aspect of the child process (e.g. no `working_directory` means "don't chdir").

## `prefix`

- **`bash`** / **`sh`** — `execute` is the body of a script, run as `bash -c '<execute>'` /
  `sh -c '<execute>'`.
- **`path`** — `execute` is a program and its arguments, split with shell-style quoting rules
  (so `execute = ( /usr/bin/foo "an argument with spaces" )` works) and run directly via
  `execvp`, with no shell in between.

## `rlimit_*` syntax

Each `rlimit_*` key takes either:

- a single value, meaning the same soft and hard limit (`rlimit_nofile = 1024`), or
- `soft:hard` (`rlimit_nofile = 1024:4096`),

where either side may be the literal `infinity` for no limit.

## cgroup v2 resource controls

`cpu_weight`, `memory_max`, `memory_high`, `tasks_max` and `io_weight` are applied via a
per-service cgroup v2 leaf cgroup, nested under `rinit.slice` in whatever cgroup rinit's own
process lives in (`/sys/fs/cgroup/rinit.slice/<service>.service` when rinit runs as PID 1; a
delegated subtree of the same shape in user mode). If the unified cgroup v2 hierarchy isn't
mounted, or rinit's own cgroup isn't writable (no delegation), these fields are silently
ignored rather than failing service startup — check with `systemd-cgls` or by reading
`/sys/fs/cgroup/rinit.slice/<service>.service/*` to confirm they took effect.

## Notes on `down_signal`

Sending `down_signal` to a `bash`/`sh` script signals the shell, not necessarily the actual
program it launched with `exec`. Scripts that need the underlying program to receive the
signal directly should `exec` into it (`execute = ( exec /usr/bin/my-daemon )`) rather than
leaving it as a plain shell child.
