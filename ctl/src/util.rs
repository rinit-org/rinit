use std::collections::HashSet;

use eyre::{
    bail,
    ensure,
    Result,
};
use rinit_ipc::{
    AsyncConnection,
    Reply,
    Request,
};
use rinit_service::types::RunLevel;

/// Error out on the first service listed more than once.
pub fn ensure_no_duplicates(services: &[String]) -> Result<()> {
    let mut seen = HashSet::new();
    for service in services {
        ensure!(
            seen.insert(service.as_str()),
            "the service {service} is duplicated"
        );
    }
    Ok(())
}

pub async fn start_service(
    conn: &mut AsyncConnection,
    service: &str,
    runlevel: RunLevel,
) -> Result<bool> {
    let request = Request::StartService {
        service: service.to_owned(),
        runlevel,
    };
    match conn.send_request(request).await?? {
        Reply::Success(success) => Ok(success),
        _ => bail!("unexpected reply for service {service}"),
    }
}

/// Send one request per service, reporting each Reply::Success outcome with
/// `verb`/`verb_past` ("stop"/"stopped", ...). Exits with status 1 when any
/// service failed.
pub async fn send_service_requests(
    services: Vec<String>,
    verb: &str,
    verb_past: &str,
    make_request: impl Fn(String) -> Request,
) -> Result<()> {
    ensure_no_duplicates(&services)?;
    let mut conn = AsyncConnection::new_host_address().await?;
    let mut error = false;
    for service in services {
        match conn.send_request(make_request(service.clone())).await? {
            Ok(Reply::Success(true)) => println!("Service {service} {verb_past} successfully."),
            Ok(Reply::Success(false)) => {
                eprintln!("Service {service} failed to {verb}.");
                error = true;
            }
            Ok(_) => {
                eprintln!("Unexpected reply for service {service}.");
                error = true;
            }
            Err(err) => {
                eprintln!("Service {service} failed to {verb}: {err}");
                error = true;
            }
        }
    }

    if error {
        std::process::exit(1);
    }
    Ok(())
}
