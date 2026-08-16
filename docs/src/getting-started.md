# Getting started

rinit keeps a dependency graph of all the enabled services. To start using it, enable one or
more services with `rctl`.

## Modes

rinit works in three different modes:

- **root mode** — acting as the system service manager (running as PID 1, or supervising
  system services under an existing init)
- **user mode** — acting as a per-user service manager
- **project mode** — supervising a specific set of services for a single project

The command-line interface is the same in every mode; only the directories used for
configuration, and who the services affect, change. All three modes require `rsupervision` to
be on `PATH` — note that the process spawning code does not expand `~/` in `PATH`.

## Enable a service

```bash
rctl enable <service>
```

The service and its dependencies are enabled and will start on the next rinit startup. Pass
`--start` to start it immediately after enabling:

```bash
rctl enable --start <service>
```

## Disable a service

```bash
rctl disable <service>
```

Disabling a service does not stop it if it is currently running; stop it explicitly first (or
after) with `rctl stop <service>` if needed.

## Start and stop a service

```bash
rctl start <service>
rctl stop <service>
```

## Check status

```bash
rctl status
```

Run with one or more service names to only show those.

See the [CLI reference](cli-reference.md) for every `rctl` subcommand and flag, and
[Service files](service-files/README.md) for how to describe your own services.
