use std::sync::OnceLock;

use nix::unistd::Uid;

pub fn get_host_address() -> &'static str {
    static HOST: OnceLock<String> = OnceLock::new();
    HOST.get_or_init(|| {
        let uid = Uid::current();
        if uid.is_root() {
            "/run/rinit/.socket".to_string()
        } else {
            format!("/run/user/{}/rinit/.socket", uid.as_raw())
        }
    })
}
