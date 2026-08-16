# Bundle

A `bundle` is a named group of other services — enabling it is a shorthand for enabling all of
its contents. A bundle has no script of its own and never "runs": `Service::should_start`
always returns `false` for bundles.

```
name = my-group
type = bundle

[options]
contents = [
    service-a
    service-b
]
runlevel = default
```

## Sections

| Section | Required | Content |
|---|---|---|
| `[options]` | yes | See below. |

A file with no `[options]` section fails to parse.

## `[options]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `contents` | array | — (required, non-empty) | The services this bundle groups. |
| `runlevel` | `boot`/`default` | `default` | See [Oneshot's `[options]`](oneshot.md#options). |
