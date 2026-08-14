use std::collections::HashMap;

use rinit_service::types::{
    ListenSocket,
    SocketKind,
};

use super::SectionBuilder;

pub struct ListenSocketsBuilder {
    pub sockets: Option<Vec<ListenSocket>>,
}

impl ListenSocketsBuilder {
    pub fn new() -> Self {
        Self { sockets: None }
    }
}

impl Default for ListenSocketsBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl SectionBuilder for ListenSocketsBuilder {
    fn build(
        &mut self,
        _values: &mut HashMap<&'static str, String>,
        array_values: &mut HashMap<&'static str, Vec<String>>,
        _code_values: &mut HashMap<&'static str, String>,
    ) {
        let stream = array_values.remove("listen-stream").unwrap_or_default();
        let datagram = array_values.remove("listen-datagram").unwrap_or_default();
        self.sockets = Some(
            stream
                .into_iter()
                .map(|address| {
                    ListenSocket {
                        kind: SocketKind::Stream,
                        address,
                        name: None,
                    }
                })
                .chain(datagram.into_iter().map(|address| {
                    ListenSocket {
                        kind: SocketKind::Datagram,
                        address,
                        name: None,
                    }
                }))
                .collect(),
        );
    }

    fn section_name(&self) -> &'static str {
        "sockets"
    }

    fn get_fields(&self) -> &'static [&'static str] {
        &[]
    }

    fn get_array_fields(&self) -> &'static [&'static str] {
        &["listen-stream", "listen-datagram"]
    }

    fn get_code_fields(&self) -> &'static [&'static str] {
        &[]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn parse_section() {
        let mut builder = ListenSocketsBuilder::new();
        assert!(
            builder
                .parse_until_next_section(&[
                    "listen-stream = [ 8080 /run/app.sock ]",
                    "listen-datagram = [ /run/app-dgram.sock ]",
                ])
                .unwrap()
                .is_empty()
        );

        // ArrayParser sorts array values alphabetically, so "/run/app.sock"
        // (starting with '/') sorts before "8080".
        let sockets = builder.sockets.unwrap();
        assert_eq!(sockets.len(), 3);
        assert_eq!(sockets[0].kind, SocketKind::Stream);
        assert_eq!(sockets[0].address, "/run/app.sock");
        assert_eq!(sockets[1].kind, SocketKind::Stream);
        assert_eq!(sockets[1].address, "8080");
        assert_eq!(sockets[2].kind, SocketKind::Datagram);
        assert_eq!(sockets[2].address, "/run/app-dgram.sock");
    }
}
