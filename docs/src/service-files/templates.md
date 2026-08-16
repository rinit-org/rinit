# Templates

A template lets one service file back multiple instances — e.g. a `getty@` template started
once per tty as `getty@tty1`, `getty@tty2`, etc., the same idea as systemd template units.

## Writing a template

Name the file with a trailing `@`: `getty@.system` / `getty@.user`. Inside it, `name` must also
end in `@`:

```
name = getty@
type = oneshot

[start]
prefix = bash
execute = (
    agetty %i
)

[options]
dependencies = [ base@%i ]

[env]
INSTANCE = "%i"
```

## Instantiating

Enabling `getty@tty1` looks for an exact `getty@tty1.system`/`.user` file first; if none
exists and the name contains `@`, it falls back to the template file `getty@.system`/`.user`
and substitutes `%i` with `tty1` everywhere it appears:

- the `execute` body
- `dependencies` / `requires` / `requires-one` entries
- `[env]` values
- `listen-stream` / `listen-datagram` addresses and socket names
- providers, for a `virtual` service

The instantiated service's name becomes `getty@tty1` (the template's `getty@` name with the
instance appended), and its dependencies are substituted the same way — `base@%i` becomes
`base@tty1`, which is itself resolved (as an exact file, or another template) when the graph is
built.

`%i` is a literal substring match, not a full templating language: there is no escaping, and
no other specifiers exist today.
