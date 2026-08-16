# Environment

The `[env]` section sets environment variables for a service's scripts (`[start]`/`[stop]` for
a oneshot, `[run]`/`[finish]` for a longrun).

```
[env]
RUST_LOG = "info"
DATABASE_URL = "postgres:///mydb"
BARE_VALUE = hello
```

Unlike every other section, `[env]` is *not* `key = value` pairs matched against a fixed list
of field names — any key is accepted, and it becomes the variable name verbatim. The value is
unescaped with shell-style quoting rules (so `"a value with spaces"` and `'single quoted'` both
work, and an unquoted bare word like `hello` is taken literally).

At exec time these are merged over rinit's own environment, in this order (later wins):

1. rinit's own environment (inherited by the child by default)
2. this section's variables
3. variables loaded from `environment_files`, if any (see below)

## `environment_files`

```
[env]
environment_files = [ /etc/my-service/env /run/my-service/env ]
```

`environment_files` is the one reserved key in `[env]` — every other key becomes a literal
environment variable name (see above), but this one instead takes an array of paths to
`KEY=VALUE` files loaded at process start, in the same style as an `EnvironmentFile` in
systemd. It uses the same array syntax as `dependencies` and friends (space-separated, can
span multiple lines) rather than the unescaped single-value syntax the rest of `[env]` uses.
Files are read in the order listed, later files overriding earlier ones; the loaded values sit
below this section's own variables in the precedence order above. A service named
`environment_files` in its own right isn't representable — pick a different variable name if
you need one.
