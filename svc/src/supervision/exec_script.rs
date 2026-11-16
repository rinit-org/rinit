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
    sys::{
        resource::{
            setrlimit,
            Resource,
        },
        signal::{
            SigSet,
            SigmaskHow,
        },
        stat::{
            umask as set_umask,
            Mode,
        },
    },
    unistd::{
        Group,
        Pid,
        User,
    },
};
use rinit_service::types::{
    ResourceLimits,
    Script,
    ScriptEnvironment,
    ScriptPrefix,
};
use tokio::process::Command;

use crate::supervision::{
    cgroup,
    SupervisedChild,
};

fn apply_rlimits(rlimits: &ResourceLimits) -> std::io::Result<()> {
    for (resource, limit) in [
        (Resource::RLIMIT_NOFILE, rlimits.nofile),
        (Resource::RLIMIT_NPROC, rlimits.nproc),
        (Resource::RLIMIT_CORE, rlimits.core),
        (Resource::RLIMIT_AS, rlimits.r#as),
    ] {
        if let Some(limit) = limit {
            setrlimit(resource, limit.soft, limit.hard)?;
        }
    }
    Ok(())
}

pub async fn exec_script(
    service_name: &str,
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
    // `Command::uid`/`gid` alone only call setuid(2)/setgid(2): they do not
    // touch the supplementary group list, so a child would otherwise keep
    // every group the parent (root, in system mode) belongs to. When a user
    // is given, resolve its own username and primary gid so pre_exec can
    // call initgroups(3) for it below, and so a `User=` without a `Group=`
    // drops into that user's primary group instead of silently staying in
    // the parent's group (typically gid 0).
    let mut initgroups_for: Option<(std::ffi::CString, nix::unistd::Gid)> = None;
    if let Some(user) = &script.user {
        let user_info = User::from_name(user)
            .with_context(|| format!("unable to get UID for user {}", user))?
            .with_context(|| format!("unable to find UID for user {}", user))?;
        cmd.uid(user_info.uid.as_raw());
        let target_gid = if let Some(group) = &script.group {
            Group::from_name(group)
                .with_context(|| format!("unable to get GID for group {}", group))?
                .with_context(|| format!("unable to find GID for group {}", group))?
                .gid
        } else {
            user_info.gid
        };
        cmd.gid(target_gid.as_raw());
        initgroups_for = Some((
            std::ffi::CString::new(user.as_str())
                .with_context(|| format!("invalid user name {}", user))?,
            target_gid,
        ));
    } else if let Some(group) = &script.group {
        cmd.gid(
            Group::from_name(group)
                .with_context(|| format!("unable to get GID for group {}", group))?
                .with_context(|| format!("unable to find GID for group {}", group))?
                .gid
                .as_raw(),
        );
    }
    if let Some(working_directory) = &script.working_directory {
        cmd.current_dir(working_directory);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let listen_fds_owned: Vec<RawFd> = listen_fds.to_vec();
    let script_umask = script.umask;
    let nice = script.nice;
    let oom_score_adjust = script.oom_score_adjust;
    let rlimits = script.rlimits;
    // Create/configure the cgroup from here (async, parent side) since it
    // may involve several syscalls; only the final move-self-into-it has to
    // happen post-fork, in pre_exec, so the process never runs a single
    // instruction outside its cgroup.
    let cgroup_dir = cgroup::prepare_service_cgroup(service_name, &script.cgroup);
    unsafe {
        cmd.pre_exec(move || -> Result<(), std::io::Error> {
            // Runs post-fork, pre-exec, while still root: this is the only
            // point at which the supplementary group list can be replaced.
            // std applies the uid/gid set via `Command::uid`/`gid` after all
            // pre_exec closures have run, so setuid(2) hasn't happened yet.
            if let Some((user, gid)) = &initgroups_for {
                nix::unistd::initgroups(user, *gid)?;
            }
            // Logging is deliberately not attempted for these two
            // best-effort steps (and their failures aren't fatal): rsvc's
            // file writer runs in `WriteMode::Async`, i.e. a dedicated OS
            // thread that fork(2) doesn't clone. If that thread happened to
            // hold the writer's internal lock at the moment of fork, this
            // (single-threaded, post-fork) child would deadlock trying to
            // acquire it here, hanging forever before ever reaching exec.
            let mask = SigSet::empty();
            let _ = mask.thread_swap_mask(SigmaskHow::SIG_SETMASK);
            // create a new process group
            let _ = nix::unistd::setpgid(Pid::from_raw(0), Pid::from_raw(0));
            if let Some(mask) = script_umask {
                set_umask(Mode::from_bits_truncate(mask));
            }
            if let Some(dir) = &cgroup_dir {
                cgroup::join_self(dir)?;
            }
            apply_rlimits(&rlimits)?;
            if let Some(nice) = nice {
                // PRIO_PROCESS with pid 0 targets the calling (post-fork,
                // pre-exec) process; setpriority is a plain syscall wrapper.
                if libc::setpriority(libc::PRIO_PROCESS, 0, nice) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            if let Some(oom_score_adjust) = oom_score_adjust {
                std::fs::write("/proc/self/oom_score_adj", oom_score_adjust.to_string())?;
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

    use rinit_service::types::{
        RLimit,
        ScriptPrefix,
    };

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
            "test",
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
        let child = exec_script("test", &script, &ScriptEnvironment::new(), &[], &[], &[])
            .await
            .unwrap();
        let output = child.wait_with_output().await.unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim(),
            "an arg with spaces second"
        );
    }

    #[tokio::test]
    async fn test_working_directory_umask_nice() {
        let mut script = Script::new(
            ScriptPrefix::Sh,
            "echo \"CWD=$(pwd) UMASK=$(umask)\"; cat /proc/self/stat".to_string(),
        );
        let dir = std::env::temp_dir().canonicalize().unwrap();
        script.working_directory = Some(dir.to_string_lossy().to_string());
        script.umask = Some(0o027);
        script.nice = Some(5);

        let child = exec_script("test", &script, &ScriptEnvironment::new(), &[], &[], &[])
            .await
            .unwrap();
        let output = child.wait_with_output().await.unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let mut lines = stdout.lines();

        let first_line = lines.next().unwrap();
        assert!(first_line.contains(&format!("CWD={}", dir.display())));
        assert!(first_line.contains("027"), "unexpected umask output: {first_line}");

        // /proc/[pid]/stat's 2nd field (comm) can itself contain spaces and
        // parens, so split after the last ')' before indexing the rest.
        let stat_line = lines.next().unwrap();
        let fields: Vec<&str> = stat_line.rsplit_once(')').unwrap().1.split_whitespace().collect();
        let nice_value: i32 = fields[16].parse().unwrap();
        assert_eq!(nice_value, 5);
    }

    #[tokio::test]
    async fn test_oom_score_adjust_and_rlimit_nofile() {
        let mut script = Script::new(
            ScriptPrefix::Sh,
            "cat /proc/self/oom_score_adj; ulimit -n".to_string(),
        );
        script.oom_score_adjust = Some(300);
        script.rlimits.nofile = Some(RLimit { soft: 1024, hard: 2048 });

        let child = exec_script("test", &script, &ScriptEnvironment::new(), &[], &[], &[])
            .await
            .unwrap();
        let output = child.wait_with_output().await.unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let mut lines = stdout.lines();
        assert_eq!(lines.next().unwrap().trim(), "300");
        assert_eq!(lines.next().unwrap().trim(), "1024");
    }

    #[tokio::test]
    async fn test_cgroup_membership_and_weight() {
        use rinit_service::types::CGroupSettings;

        // rinit's own cgroup isn't always delegated (e.g. a plain login
        // session, or a container without the unified hierarchy mounted) —
        // in that case cgroup support is skipped entirely, so nothing here
        // is exercisable.
        let Some(dir) =
            cgroup::prepare_service_cgroup("rinit-test-cgroup-weight", &CGroupSettings::default())
        else {
            return;
        };

        let mut script = Script::new(ScriptPrefix::Sh, "cat /proc/self/cgroup".to_string());
        script.cgroup.cpu_weight = Some(200);

        let child = exec_script("rinit-test-cgroup-weight", &script, &ScriptEnvironment::new(), &[], &[], &[])
            .await
            .unwrap();
        let output = child.wait_with_output().await.unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();

        assert!(
            stdout.trim_end().ends_with(&format!("0::{}", dir.strip_prefix("/sys/fs/cgroup").unwrap().display())),
            "child did not end up in the expected cgroup: {stdout}"
        );
        let weight = std::fs::read_to_string(dir.join("cpu.weight")).unwrap();
        assert_eq!(weight.trim(), "200");

        let _ = std::fs::remove_dir(&dir);
    }
}
