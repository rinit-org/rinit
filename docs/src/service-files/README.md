# Service files

A service file describes one service: what to run, how to supervise it, and what it depends
on. This chapter documents the on-disk grammar as implemented by the parser
(`parser/src/section/*_builder.rs`, `parser/src/service/*.rs`) — every field name and default
below is read directly from that code, not aspirational.

## File location and naming

rinit looks for service files in `<configdir>/<mode>` and `<datadir>/<mode>`, where `<mode>`
is `system` when running as root and `user` otherwise (root mode also falls back to the
system data directory's `user` subdirectory, so system-wide user services can be shared). The
exact directories depend on `dirs.conf` / the `RINIT_*` environment variables; see
[Installation](../installation.md).

A service named `foo` is read from a file called `foo.system` (root mode) or `foo.user` (user
mode) — **the file extension carries the mode, not the service type**. There is one file per
service, and the file's `name` field (see below) must match the file's stem or rinit rejects
it.

## File syntax

A service file is a flat, line-oriented format, not TOML/YAML/INI-with-nesting. There are four
building blocks:

- **Key/value pairs** — `key = value`, one per line. Leading/trailing whitespace around the
  key and value is trimmed.
- **Sections** — a line of the form `[name]` starts a section; every key/value pair until the
  next `[...]` line (or end of file) belongs to it. Which section names are valid, and which
  keys each accepts, depends on the service type (see the following chapters).
- **Arrays** — `key = [ a b c ]`, space-separated (no commas). Can also span multiple lines:
  ```
  dependencies = [
      foo
      bar
  ]
  ```
  Arrays cannot be empty and cannot contain duplicate values — either is a parse error, so
  simply omit the key instead of writing `key = [ ]` to mean "none".
- **Code blocks** — `key = (`, followed by arbitrary lines (kept byte-for-byte, including
  leading whitespace), followed by a lone `)`. Used for the `execute` field of a
  [Script](script.md) since its content is shell code that may itself contain `=` or `[`.
  ```
  execute = (
      echo "hello, world"
  )
  ```

Blank lines are ignored everywhere. There is no comment syntax.

## The first two lines

Every service file starts with exactly two key/value pairs, in this order, before any
section:

```
name = <service name>
type = <bundle|longrun|oneshot>
```

`name` must equal the file's stem (without the `.system`/`.user` extension) — this is checked
by the loader (`rctl`/`rsvc`), not the file parser itself, so a standalone parse can succeed
even if the names would later mismatch. `type` selects which sections are valid; see:

- [Oneshot](oneshot.md) — runs once, e.g. a mount or a setup step
- [Longrun](longrun.md) — a supervised daemon, restarted while enabled
- [Bundle](bundle.md) — a named group of other services

A fourth kind, `virtual`, exists in the data model (`rinit_service::types::Service::Virtual`,
a name plus a list of concrete providers) but has no file syntax yet — it can only be
constructed programmatically today.

## Templates

A file named `foo@.system`/`foo@.user` is a *template*: enabling `foo@bar` instantiates it
with `%i` replaced by `bar` everywhere (execute strings, dependencies, environment values,
socket addresses). See [Templates](templates.md).
