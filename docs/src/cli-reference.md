# CLI reference

`rctl` is the command-line client for rinit; every subcommand below talks to `rsvc` over its
local socket where relevant, and otherwise edits the on-disk dependency graph directly. Run
`rctl <subcommand> --help` for the authoritative, always-up-to-date flag list — this page is a
summary.

## `rctl enable <services>...`

Enable one or more services (and their dependencies), so they start on the next rinit startup.

| Flag | Meaning |
|---|---|
| `--start` / `-s` | Also start the service(s) immediately, if `rsvc` is reachable. |
| `--atomic-changes` | Enable all listed services as a single all-or-nothing graph update, instead of one at a time. |
| `--runlevel <boot\|default>` | Runlevel the services must belong to (default: `default`). |
| `--stop-at-errors` | Abort on the first failure instead of continuing with the remaining services. |

## `rctl disable [services]...`

Disable one or more services. This does not stop a currently-running service — stop it
separately with `rctl stop` if needed.

| Flag | Meaning |
|---|---|
| `--atomic-changes` | Disable all listed services as a single all-or-nothing graph update. |
| `--runlevel <boot\|default>` | Runlevel the services must belong to (default: `default`). |

## `rctl start [services]...`

Start each given, already-enabled service in turn, reporting success/failure per service.
With no service names, this is a no-op.

| Flag | Meaning |
|---|---|
| `--runlevel <boot\|default>` | Runlevel the services belong to (default: `default`). |

## `rctl stop [services]...`

Stop each given service. Same `--runlevel` flag as `start`.

## `rctl restart [services]...`

Restart each given service. Same `--runlevel` flag as `start`.

## `rctl status [services]...`

Print the state of every enabled service, or only the ones named. Output is colored when
stdout is a terminal.

## `rctl log <service>`

Print a running service's log lines, filtered from rinit's single rotating log file by service
name tag.

| Flag | Meaning |
|---|---|
| `-n, --lines <N>` | Number of lines to show (default: `50`). |
| `-f, --follow` | Keep printing new lines as they are appended. |

## `rctl reload`

Ask `rsvc` to reload the dependency graph from disk, picking up changes made by `enable`/
`disable` without restarting `rsvc` itself.

## `rctl reboot` / `rctl poweroff` / `rctl soft-reboot`

Ask `rsvc` (when running as PID 1) to reboot, power off, or perform a soft-reboot
(`kexec`-style re-exec without a full hardware reset) respectively. These take no arguments.
