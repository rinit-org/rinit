use std::{
    net::{
        TcpListener,
        UdpSocket,
    },
    os::unix::{
        io::{
            AsRawFd,
            RawFd,
        },
        net::{
            UnixDatagram,
            UnixListener,
        },
    },
};

use anyhow::{
    Context,
    Result,
};
use rinit_service::types::{
    ListenSocket,
    SocketKind,
};

/// A socket rinit has opened (and, for stream sockets, is listening on) on
/// behalf of a service. Kept alive for as long as the service is
/// supervised: dropping it closes the socket.
pub enum OpenSocket {
    Tcp(TcpListener),
    Udp(UdpSocket),
    Unix(UnixListener),
    UnixDatagram(UnixDatagram),
}

impl OpenSocket {
    pub fn as_raw_fd(&self) -> RawFd {
        match self {
            OpenSocket::Tcp(s) => s.as_raw_fd(),
            OpenSocket::Udp(s) => s.as_raw_fd(),
            OpenSocket::Unix(s) => s.as_raw_fd(),
            OpenSocket::UnixDatagram(s) => s.as_raw_fd(),
        }
    }
}

/// Open (bind, and for stream sockets, listen on) every socket declared for
/// a service, without handing any of them to a process yet.
///
/// Callers are expected to keep the returned sockets alive for as long as
/// the service is supervised, passing their file descriptors to every
/// spawned attempt: this way the kernel queues incoming connections or
/// datagrams while the service is starting or restarting, instead of
/// refusing them.
pub fn open_listen_sockets(sockets: &[ListenSocket]) -> Result<Vec<OpenSocket>> {
    sockets.iter().map(open_one).collect()
}

fn open_one(socket: &ListenSocket) -> Result<OpenSocket> {
    // A bare port number means "listen on all interfaces", matching
    // systemd's ListenStream=/ListenDatagram= convention.
    if let Ok(port) = socket.address.parse::<u16>() {
        return open_inet(&format!("0.0.0.0:{port}"), socket.kind)
            .with_context(|| format!("unable to listen on port {port}"));
    }
    if socket.address.parse::<std::net::SocketAddr>().is_ok() {
        return open_inet(&socket.address, socket.kind)
            .with_context(|| format!("unable to listen on {}", socket.address));
    }
    open_unix(&socket.address, socket.kind)
        .with_context(|| format!("unable to listen on unix socket {}", socket.address))
}

fn open_inet(
    addr: &str,
    kind: SocketKind,
) -> Result<OpenSocket> {
    Ok(match kind {
        SocketKind::Stream => OpenSocket::Tcp(TcpListener::bind(addr)?),
        SocketKind::Datagram => OpenSocket::Udp(UdpSocket::bind(addr)?),
    })
}

fn open_unix(
    path: &str,
    kind: SocketKind,
) -> Result<OpenSocket> {
    // Remove a stale socket left behind by a previous run, same as rinit
    // already does for the sd_notify socket.
    let _ = std::fs::remove_file(path);
    Ok(match kind {
        SocketKind::Stream => OpenSocket::Unix(UnixListener::bind(path)?),
        SocketKind::Datagram => OpenSocket::UnixDatagram(UnixDatagram::bind(path)?),
    })
}

/// Names advertised via `LISTEN_FDNAMES`, in the same order as the sockets:
/// each socket's own `name` when set, otherwise its index.
pub fn listen_socket_names(sockets: &[ListenSocket]) -> Vec<String> {
    sockets
        .iter()
        .enumerate()
        .map(|(i, s)| s.name.clone().unwrap_or_else(|| i.to_string()))
        .collect()
}
