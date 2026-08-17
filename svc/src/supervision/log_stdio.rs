use std::future;

use eyre::Result;
use tokio::{
    io::AsyncReadExt,
    process::{
        ChildStderr,
        ChildStdout,
    },
    select,
};
use tracing::{
    info,
    warn,
};

pub enum StdioType {
    Stdout,
    Stderr,
}

impl From<StdioType> for &'static str {
    fn from(s: StdioType) -> &'static str {
        match s {
            StdioType::Stdout => "stdout",
            StdioType::Stderr => "stderr",
        }
    }
}

pub fn log_buf(
    service: &str,
    previous_line: &mut String,
    buf: &[u8],
    stdio: &'static str,
) -> Result<()> {
    if buf.is_empty() {
        if !previous_line.is_empty() {
            info!("[{service}] [{stdio}] {previous_line}");
            previous_line.clear();
        }
        return Ok(());
    }
    // Lossy rather than strict: a chunk boundary can legitimately split a
    // multi-byte UTF-8 character across two reads, and a service's output is
    // not guaranteed to be UTF-8 at all (arbitrary binaries write arbitrary
    // bytes to stdout/stderr). Erroring out here would silently drop the
    // whole buffered chunk instead of logging it.
    let buf = String::from_utf8_lossy(buf);
    let buf: &str = &buf;
    let mut last_newline = 0;
    // If there is output remaining from the latest read call
    // and there is a newline in buf
    if let Some(index) = buf.find('\n').filter(|_| !previous_line.is_empty()) {
        // print the resulting line
        info!("[{service}] [{stdio}] {previous_line}{}", &buf[..index]);
        previous_line.clear();
        last_newline = index + 1;
    }

    // iterate all other lines and stop when either the newline found
    // was the last character or the there are no more newlines
    while let Some(index) = buf.get(last_newline..).and_then(|b| b.find('\n')) {
        // the index returned from find refers to new &str buf[last_newline..]
        // so we need to port it back for buf, by adding last_new_line to it
        let index = last_newline + index;
        // print every line
        info!("[{service}] [{stdio}] {}", &buf[last_newline..index]);
        last_newline = index + 1;
    }

    // if there are characters after the last newline, store them
    // so that they can be print in the next loop
    if last_newline != buf.len() {
        previous_line.push_str(&buf[last_newline..]);
    }

    Ok(())
}

pub async fn log_output(
    service: String,
    mut stdout: ChildStdout,
    mut stderr: ChildStderr,
    mut rx: tokio::sync::oneshot::Receiver<()>,
) -> Result<()> {
    let service = service.as_str();
    let mut stdout_line = String::new();
    let mut stderr_line = String::new();
    let mut stdout_open = true;
    let mut stderr_open = true;
    loop {
        let mut stdout_buf = [0; 512];
        let mut stderr_buf = [0; 512];
        select! {
            read = async {
                if stdout_open {
                    stdout.read(&mut stdout_buf[..]).await
                } else {
                    future::pending::<()>().await;
                    unreachable!()
                }
            } => {
                match read {
                    // No input, the writing end has been closed
                    Ok(0) => {
                        stdout_open = false;
                    }
                    Ok(n) => {
                        if let Err(err) = log_buf(service, &mut stdout_line, &stdout_buf[..n], "stdout") {
                            warn!("{err}");
                        }
                    }
                    Err(err) => Err(err)?,
                }
            },
            read = async {
                if stderr_open {
                    stderr.read(&mut stderr_buf[..]).await
                } else {
                    future::pending::<()>().await;
                    unreachable!()
                }
            } => {
                match read {
                    // No input, the writing end has been closed
                    Ok(0) => {
                        stderr_open = false;
                    }
                    Ok(n) => {
                        if let Err(err) = log_buf(service, &mut stderr_line, &stderr_buf[..n], "stderr") {
                            warn!("{err}");
                        }
                    }
                    Err(err) => Err(err)?,
                }
            }
            _ = &mut rx => {
                break;
            }
        }

        // If both ends are closed, exit out of the loop
        if !stdout_open && !stderr_open {
            break;
        }
    }

    if let Err(err) = log_buf(service, &mut stdout_line, &[], "stdout") {
        warn!("{err}");
    }

    if let Err(err) = log_buf(service, &mut stderr_line, &[], "stderr") {
        warn!("{err}");
    }

    Ok(())
}
