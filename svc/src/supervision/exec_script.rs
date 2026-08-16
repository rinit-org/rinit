use std::{
    collections::HashMap,
    env,
    os::unix::io::RawFd,
    process::Stdio,
};

/// Parse a simple `KEY=VALUE` environment file.
///
/// Lines starting with `#` are comments. Surrounding quotes on values are
/// stripped. Non-conforming lines are silently ignored.
fn parse_env_file(path: &str) -> Vec<(String, String)> {
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("failed to read environment file {path}: {e}");
            return Vec::new();
        }
    };
    let mut vars = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim().to_string();
            let value = value
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_string();
            if !key.is_empty() {
                vars.push((key, value));
            }
        }
    }
    vars
}

use eyre::{
    ContextCompat,
    WrapErr,
    Result,
};
use nix::{
    sys::signal::{
        SigSet,
        SigmaskHow,
    },
    unistd::{
        Group,
        Pid,
        User,
    },
};
use rinit_service::types::{
    Script,
    ScriptEnvironment,
    ScriptPrefix,
};
use tokio::process::Command;
use tracing::warn;

use crate::supervision::SupervisedChild;

pub async fn exec_script(
    script: &Script,
    env: &ScriptEnvironment,
    extra_env: &[(&str, &str)],
    listen_fds: &[RawFd],
    listen_names: &[String],
) -> Result<SupervisedChild> {
    // The fd numbering used by the systemd socket-passing protocol.
    const SD_LISTEN_FDS_START: i32 = 3;

    let (exe, args): (String, Vec<String>) = if listen_fds.is_empty() {
        match &script.prefix {
            ScriptPrefix::Bash => ("bash".to_string(), vec!["-c".to_string(), script.execute.clone()]),
            ScriptPrefix::Path => {
                let mut parts = shell_words::split(&script.execute)
                    .with_context(|| format!("invalid arguments in `{}`", script.execute))?;
                let exe = if parts.is_empty() { String::new() } else { parts.remove(0) };
                (exe, parts)
            }
            ScriptPrefix::Sh => ("sh".to_string(), vec!["-c".to_string(), script.execute.clone()]),
        }
    } else {
        // LISTEN_PID must equal the pid of the process that ends up using
        // the fds. Command builds the child's environment before fork(), so
        // there is no way for us to inject a value that depends on the
        // forked child's own pid from here. Instead, exec through a shell
        // that computes its own pid (`$$`) and exports it right before
        // `exec`ing the real program: since `exec` doesn't change the pid,
        // the final process ends up with an accurate LISTEN_PID.
        match &script.prefix {
            ScriptPrefix::Bash | ScriptPrefix::Sh => {
                let shell = if matches!(script.prefix, ScriptPrefix::Bash) {
                    "bash"
                } else {
                    "sh"
                };
                (
                    shell.to_string(),
                    vec![
                        "-c".to_string(),
                        format!("export LISTEN_PID=$$; {}", script.execute),
                    ],
                )
            }
            ScriptPrefix::Path => {
                let mut parts = shell_words::split(&script.execute)
                    .with_context(|| format!("invalid arguments in `{}`", script.execute))?;
                let target = if parts.is_empty() { String::new() } else { parts.remove(0) };
                let mut args = vec![
                    "-c".to_string(),
                    "export LISTEN_PID=$$; exec \"$0\" \"$@\"".to_string(),
                    target,
                ];
                args.extend(parts);
                ("sh".to_string(), args)
            }
        }
    };
    let mut cmd = Command::new(&exe);
    cmd.args(&args);
    if let Some(user) = &script.user {
        cmd.uid(
            User::from_name(user)
                .with_context(|| format!("unable to get UID for user {}", user))?
                .with_context(|| format!("unable to find UID for user {}", user))?
                .uid
                .as_raw(),
        );
    }
    if let Some(group) = &script.group {
        cmd.gid(
            Group::from_name(group)
                .with_context(|| format!("unable to get GID for group {}", group))?
                .with_context(|| format!("unable to find GID for group {}", group))?
                .gid
                .as_raw(),
        );
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let listen_fds_owned: Vec<RawFd> = listen_fds.to_vec();
    unsafe {
        cmd.pre_exec(move || -> Result<(), std::io::Error> {
            let mask = SigSet::empty();
            if let Err(err) = mask.thread_swap_mask(SigmaskHow::SIG_SETMASK) {
                warn!("failed to unblock signals: {:#?}", err);
            }
            // create a new process group
            if let Err(err) = nix::unistd::setpgid(Pid::from_raw(0), Pid::from_raw(0)) {
                warn!("failed to create new process group: {:#?}", err);
            }
            // Place the pre-opened listen sockets at fd 3, 4, ... as
            // required by the systemd socket-passing protocol.
            for (i, fd) in listen_fds_owned.iter().enumerate() {
                let target = SD_LISTEN_FDS_START + i as i32;
                if *fd != target {
                    nix::unistd::dup2(*fd, target)?;
                }
            }
            Ok(())
        })
    };

    let mut merged_env: HashMap<String, String> = env::vars()
        .chain(env.contents.iter().cloned())
        .chain(
            env.environment_files
                .iter()
                .flat_map(|path| parse_env_file(path)),
        )
        .chain(extra_env.iter().map(|(k, v)| (k.to_string(), v.to_string())))
        .collect();
    if !listen_fds.is_empty() {
        merged_env.insert("LISTEN_FDS".to_string(), listen_fds.len().to_string());
        if !listen_names.is_empty() {
            merged_env.insert("LISTEN_FDNAMES".to_string(), listen_names.join(":"));
        }
        // LISTEN_PID is deliberately not set here; see the shell wrapper above.
    }
    cmd.envs(merged_env);
    let child = cmd.spawn().context("unable to spawn script")?;

    // Register the pid so the PID 1 zombie reaper leaves it for Child::wait
    Ok(SupervisedChild::new(child))
}

#[cfg(test)]
mod test {
    use std::os::unix::{
        io::AsRawFd,
        net::UnixDatagram,
    };

    use rinit_service::types::ScriptPrefix;

    use super::*;

    /// Verify that a fd handed to `exec_script` ends up at fd 3 in the child
    /// (usable, carrying the right data), that `LISTEN_FDS` reflects the
    /// count, and that `LISTEN_PID` matches the child's actual pid — the
    /// part that requires the shell-wrapper trick to get right.
    async fn check_listen_fds(prefix: ScriptPrefix) {
        let (parent_end, child_end) = UnixDatagram::pair().unwrap();
        parent_end.send(b"hello").unwrap();

        let body = "echo \"PID=$LISTEN_PID FDS=$LISTEN_FDS ACTUAL=$$\"; head -c 5 <&3";
        // ScriptPrefix::Path has no shell to interpret the body (redirections,
        // `;`, `$$`, ...), so it has to live in a file that gets `sh`'d.
        let mut script_file = None;
        let execute = match prefix {
            ScriptPrefix::Bash | ScriptPrefix::Sh => body.to_string(),
            ScriptPrefix::Path => {
                let path = std::env::temp_dir()
                    .join(format!("rinit-test-listen-fds-{:?}", std::thread::current().id()));
                std::fs::write(&path, body).unwrap();
                let execute = format!("sh {}", path.display());
                script_file = Some(path);
                execute
            }
        };
        let script = Script::new(prefix, execute);
        let child = exec_script(
            &script,
            &ScriptEnvironment::new(),
            &[],
            &[child_end.as_raw_fd()],
            &["test".to_string()],
        )
        .await
        .unwrap();
        let output = child.wait_with_output().await.unwrap();
        if let Some(path) = script_file {
            let _ = std::fs::remove_file(path);
        }
        let stdout = String::from_utf8(output.stdout).unwrap();

        let pid_line = stdout.lines().next().unwrap();
        let pid: &str = pid_line
            .split("PID=")
            .nth(1)
            .unwrap()
            .split(' ')
            .next()
            .unwrap();
        let fds: &str = pid_line.split("FDS=").nth(1).unwrap().split(' ').next().unwrap();
        let actual: &str = pid_line.split("ACTUAL=").nth(1).unwrap().trim();

        assert_eq!(fds, "1");
        assert_eq!(pid, actual, "LISTEN_PID must match the process' own pid");
        assert!(stdout.contains("hello"), "fd 3 did not carry the passed socket's data");
    }

    #[tokio::test]
    async fn test_listen_fds_bash() {
        check_listen_fds(ScriptPrefix::Bash).await;
    }

    #[tokio::test]
    async fn test_listen_fds_sh() {
        check_listen_fds(ScriptPrefix::Sh).await;
    }

    #[tokio::test]
    async fn test_listen_fds_path() {
        check_listen_fds(ScriptPrefix::Path).await;
    }

    #[tokio::test]
    async fn test_path_prefix_quoted_args() {
        // `echo` is resolved via PATH by `Command`, same as e.g. "sh".
        let script = Script::new(
            ScriptPrefix::Path,
            r#"echo "an arg with spaces" second"#.to_string(),
        );
        let child = exec_script(&script, &ScriptEnvironment::new(), &[], &[], &[])
            .await
            .unwrap();
        let output = child.wait_with_output().await.unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim(),
            "an arg with spaces second"
        );
    }
}
