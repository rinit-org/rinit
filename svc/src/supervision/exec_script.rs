use std::{
    collections::HashMap,
    env,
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

use anyhow::{
    Context,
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
use tokio::process::{
    Child,
    Command,
};
use tracing::warn;

pub async fn exec_script(
    script: &Script,
    env: &ScriptEnvironment,
    extra_env: &[(&str, &str)],
) -> Result<Child> {
    let (exe, args) = match &script.prefix {
        ScriptPrefix::Bash => ("bash", vec!["-c", &script.execute]),
        ScriptPrefix::Path => {
            let mut split = script.execute.split_whitespace().peekable();
            (split.next().unwrap_or(""), split.collect())
        }
        ScriptPrefix::Sh => ("sh", vec!["-c", &script.execute]),
    };
    let mut cmd = Command::new(exe);
    // TODO: Use a proper splitting function
    cmd.args(args);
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
            Ok(())
        })
    };

    let merged_env: HashMap<String, String> = env::vars()
        .chain(env.contents.iter().cloned())
        .chain(
            env.environment_files
                .iter()
                .flat_map(|path| parse_env_file(path)),
        )
        .chain(extra_env.iter().map(|(k, v)| (k.to_string(), v.to_string())))
        .collect();
    cmd.envs(merged_env);
    let child = cmd.spawn().context("unable to spawn script")?;

    Ok(child)
}
