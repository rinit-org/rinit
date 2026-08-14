use serde::{
    Deserialize,
    Serialize,
};
use serde_with::skip_serializing_none;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketKind {
    Stream,
    Datagram,
}

/// A socket that rinit opens and keeps listening on behalf of a longrun
/// service, then hands to the process via the systemd-compatible
/// socket-passing protocol (fds starting at 3, `LISTEN_FDS`,
/// `LISTEN_FDNAMES`, `LISTEN_PID`).
///
/// The socket is opened once, before the service is first started, and is
/// kept open by rinit across restarts. This means connections or datagrams
/// that arrive while the service is (re)starting are queued by the kernel
/// instead of being refused, matching systemd's socket-activation guarantee.
#[skip_serializing_none]
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ListenSocket {
    pub kind: SocketKind,
    /// A bare port ("8080"), an "address:port" pair, or a filesystem path
    /// for a UNIX socket.
    pub address: String,
    /// Advertised via `LISTEN_FDNAMES`. Defaults to the socket's index in
    /// the list when unset.
    pub name: Option<String>,
}
