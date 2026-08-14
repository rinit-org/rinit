use serde::{
    Deserialize,
    Serialize,
};
use serde_with::skip_serializing_none;

use super::*;

#[skip_serializing_none]
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Longrun {
    pub name: String,
    pub run: Script,
    pub finish: Option<Script>,
    #[serde(flatten)]
    pub options: ServiceOptions,
    #[serde(flatten, default, skip_serializing_if = "ScriptEnvironment::is_empty")]
    pub environment: ScriptEnvironment,
    /// Sockets rinit opens and keeps listening before starting the process,
    /// passed via the systemd socket-passing protocol. See [`ListenSocket`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sockets: Vec<ListenSocket>,
}
