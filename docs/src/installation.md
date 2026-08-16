# Installation

## Build

rinit builds with the stable Rust toolchain and has no system dependencies beyond a C
toolchain (needed to link `libc`):

```bash
cargo build --release
```

Always build (and test) the whole workspace rather than a single crate:

```bash
cargo build --workspace --release
cargo test --workspace
```

This matters because the workspace uses Cargo's version-1 resolver: building a single
package restricts feature unification to its own dependency subgraph, which can produce
spurious compile errors in `svc` unrelated to any real change.

## Install

rinit is composed of three binaries: `rctl`, `rsvc` and `rsupervision`. It can be installed
with [rinstall](https://github.com/danyspin97/rinstall) — see the usage instructions in the
rinstall documentation.

## Services

rinit needs service files to know what to run and how. These can be provided by your
distribution, by the developer of the software you want to supervise, or by a third party.
rinit maintains a set of ready-to-use service files at
[rinit-org/rinit-services](https://github.com/rinit-org/rinit-services).

See [Service files](service-files/README.md) to write your own.
