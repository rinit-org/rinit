# Listening sockets

A longrun's `[sockets]` section declares sockets that rinit itself opens (and, for stream
sockets, starts listening on) *before* the service is first started, then hands to the process
using the systemd-compatible socket-passing protocol (`LISTEN_FDS`, `LISTEN_FDNAMES`, fds
starting at 3).

```
[sockets]
listen-stream = [ 8080 /run/my-daemon.sock ]
listen-datagram = [ 9090 ]
```

Because rinit keeps the sockets open across restarts, connections or datagrams that arrive
while the service is (re)starting are queued by the kernel instead of being refused — the same
guarantee systemd gives socket-activated services.

## `[sockets]`

| Key | Type | Meaning |
|---|---|---|
| `listen-stream` | array | TCP listeners (`SOCK_STREAM`) or `AF_UNIX` stream sockets. |
| `listen-datagram` | array | UDP sockets (`SOCK_DGRAM`) or `AF_UNIX` datagram sockets. |

Each entry in either array is an address, interpreted as:

- a bare port number (`8080`) — listen on all interfaces, i.e. `0.0.0.0:8080`
- an `address:port` pair (`127.0.0.1:8080`) — listen on that address only
- anything else — a filesystem path for a Unix socket; a stale socket file left over from a
  previous run at that path is removed before binding

Sockets are advertised via `LISTEN_FDNAMES` in declaration order: `listen-stream` entries come
before `listen-datagram` entries, each named by its index (`"0"`, `"1"`, …) since there is no
syntax yet for giving a socket an explicit name.
