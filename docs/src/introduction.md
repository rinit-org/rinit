# Introduction

**rinit** is a next generation init and service manager for Linux, written in Rust. It is
inspired by [66](https://web.obarun.org/software/66), the [s6](https://skarnet.org/software/s6/)
suite, and [daemontools](http://cr.yp.to/daemontools.html).

> This project is still a work in progress. Run it at your own risk.

## Features

- Support for different types of services: _oneshot_ (run once) and _longrun_ (supervised
  daemons)
- Predictable dependencies, resolved into a graph at enable time
- Asynchronous startup of independent services
- Per-service resource limits, working directory, umask, scheduling priority and OOM score
- Socket pre-opening and passing, compatible with systemd's `LISTEN_FDS` protocol
- Service templates (`foo@instance`) for running multiple instances of the same unit
- Plain-text logging, with everything tagged by service name
- Low footprint, targeting both desktops and servers

## Components

rinit is split into three binaries:

- **`rsvc`** — the service supervisor. It runs as PID 1 or as a regular system/user daemon,
  starts and monitors services, and reaps their exit statuses.
- **`rctl`** — the command-line client used to enable, disable, start, stop and inspect
  services. It talks to `rsvc` over a local socket.
- **`rsupervision`** — helper binary used internally to supervise long-running processes.

This book documents how to write service files and how to use `rctl`. For build and
installation instructions, see the [Installation](installation.md) chapter.
