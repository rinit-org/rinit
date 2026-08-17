# Virtual

A `virtual` service is a stable name that several interchangeable concrete services can
satisfy — akin to systemd's `network.target` or OpenRC's `net`, or Debian's virtual packages.
Other services `requires =`/`dependencies =` the virtual name without caring which provider is
actually installed; whichever provider is present in the graph is the one that gets started.

```
name = cron
type = virtual

[options]
providers = [
    cronie
    fcron
]
```

With this file installed, another service can write `requires = cron` and get whichever of
`cronie`/`fcron` is enabled, without needing to know which one.

## Sections

| Section | Required | Content |
|---|---|---|
| `[options]` | yes | See below. |

A file with no `[options]` section fails to parse.

## `[options]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `providers` | array | — (required, non-empty) | Candidate concrete services, in preference order. |

## Runtime behavior

- **Starting**: the first `providers` entry that is present in the graph is started; the
  virtual service itself is immediately marked up once that provider has been asked to start
  (it doesn't wait for the provider to finish starting, same as a plain dependency edge would).
  A `virtual` service is never itself directly autostarted — like a [Bundle](bundle.md), it
  only starts as a side effect of something depending on it.
- **Stopping**: whichever provider is currently running is stopped.
- **Runlevel**: always `default`, regardless of its providers' own runlevels.
- **Missing providers**: if none of `providers` exists in the graph at all, the virtual service
  still exists as a no-op — this is different from [`requires-one`](oneshot.md#options), which
  fails to build the graph if not a single candidate is present anywhere.
