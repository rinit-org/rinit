use std::convert::TryFrom;

use serde::{
    Deserialize,
    Serialize,
};
use serde_with::skip_serializing_none;
use snafu::Snafu;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum ScriptPrefix {
    Bash,
    Path,
    Sh,
}

#[derive(Snafu, Debug)]
pub struct InvalidScriptPrefixError {
    prefix: String,
}

/// A `setrlimit(2)`-style soft/hard limit pair. `u64::MAX` means
/// `RLIM_INFINITY` (they are the same value on Linux).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct RLimit {
    pub soft: u64,
    pub hard: u64,
}

/// Per-script resource limits, applied with `setrlimit(2)` before exec.
#[skip_serializing_none]
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResourceLimits {
    pub nofile: Option<RLimit>,
    pub nproc: Option<RLimit>,
    pub core: Option<RLimit>,
    pub r#as: Option<RLimit>,
}

impl ResourceLimits {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Per-script cgroup v2 resource controls, applied to the service's own
/// cgroup before the process is moved into it. `u64::MAX` means "max" (no
/// limit), matching cgroup v2's own convention for e.g. `memory.max`.
#[skip_serializing_none]
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CGroupSettings {
    /// `cpu.weight`, 1 (lowest) to 10000 (highest), default 100
    pub cpu_weight: Option<u64>,
    /// `memory.max`, in bytes
    pub memory_max: Option<u64>,
    /// `memory.high`, in bytes
    pub memory_high: Option<u64>,
    /// `pids.max`
    pub tasks_max: Option<u64>,
    /// `io.weight`, 1 (lowest) to 10000 (highest), default 100
    pub io_weight: Option<u64>,
}

impl CGroupSettings {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl TryFrom<String> for ScriptPrefix {
    type Error = InvalidScriptPrefixError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Ok(match value.as_str() {
            "bash" => ScriptPrefix::Bash,
            "path" => ScriptPrefix::Path,
            "sh" => ScriptPrefix::Sh,
            _ => {
                InvalidScriptPrefixSnafu {
                    prefix: value.to_owned(),
                }
                .fail()?
            }
        })
    }
}

#[skip_serializing_none]
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Script {
    /// How the script will executed, i.e. by passing the program to execvp, by
    /// calling bash, etc..
    pub prefix: ScriptPrefix,
    /// The program/script to execute
    pub execute: String,
    #[serde(
        default = "Script::default_timeout",
        skip_serializing_if = "Script::is_default_timeout"
    )]
    /// How long will the supervisor wait to consider this service up?
    /// Short lived scripts have to exit within timeout milliseconds
    /// Long lived scripts have to live at timeout milliseconds
    pub timeout: u32,
    #[serde(
        default = "Script::default_timeout_kill",
        skip_serializing_if = "Script::is_default_timeout_kill"
    )]
    /// The time to wait until the script has exited after down_signal has been
    /// sent, in milliseconds
    pub timeout_kill: u32,
    #[serde(
        default = "Script::default_max_deaths",
        skip_serializing_if = "Script::is_default_max_deaths"
    )]
    /// How many times can this script dies before it is considered "down"
    pub max_deaths: u8,
    #[serde(
        default = "Script::default_down_signal",
        skip_serializing_if = "Script::is_default_down_signal"
    )]
    /// The signal to send when we want to stop/close a script/process
    pub down_signal: i32,
    pub user: Option<String>,
    pub group: Option<String>,
    pub notify: Option<u8>,
    /// Directory to chdir into before exec, equivalent to systemd's
    /// WorkingDirectory
    pub working_directory: Option<String>,
    /// The process umask, e.g. 0o022
    pub umask: Option<u32>,
    /// Scheduling priority passed to setpriority(2), -20 (highest) to 19
    /// (lowest)
    pub nice: Option<i32>,
    /// Written to /proc/self/oom_score_adj before exec, -1000 to 1000
    pub oom_score_adjust: Option<i32>,
    #[serde(default, skip_serializing_if = "ResourceLimits::is_empty")]
    pub rlimits: ResourceLimits,
    #[serde(default, skip_serializing_if = "CGroupSettings::is_empty")]
    pub cgroup: CGroupSettings,
}

impl Script {
    pub const DEFAULT_TIMEOUT: u32 = 3000;
    pub const DEFAULT_TIMEOUT_KILL: u32 = 3000;
    pub const DEFAULT_MAX_DEATHS: u8 = 3;
    // SIGHUP is the only signal that is handled by shells and that is forwarded to
    // children as well. Sending SIGTERM would only kill the shell and leave the
    // children runnning
    pub const DEFAULT_DOWN_SIGNAL: i32 = libc::SIGHUP;

    const fn default_timeout() -> u32 {
        Self::DEFAULT_TIMEOUT
    }

    fn is_default_timeout(timeout: &u32) -> bool {
        *timeout == Self::DEFAULT_TIMEOUT
    }

    const fn default_timeout_kill() -> u32 {
        Self::DEFAULT_TIMEOUT_KILL
    }

    fn is_default_timeout_kill(timeout_kill: &u32) -> bool {
        *timeout_kill == Self::DEFAULT_TIMEOUT_KILL
    }

    const fn default_max_deaths() -> u8 {
        Self::DEFAULT_MAX_DEATHS
    }

    fn is_default_max_deaths(max_deaths: &u8) -> bool {
        *max_deaths == Self::DEFAULT_MAX_DEATHS
    }

    const fn default_down_signal() -> i32 {
        Self::DEFAULT_DOWN_SIGNAL
    }

    const fn is_default_down_signal(signal: &i32) -> bool {
        *signal == Self::DEFAULT_DOWN_SIGNAL
    }

    // This function always set the default values instead of leaving None
    // Use it everywhere the script will be read and executed
    pub fn new(
        prefix: ScriptPrefix,
        execute: String,
    ) -> Self {
        Self {
            prefix,
            execute,
            timeout: Self::default_timeout(),
            timeout_kill: Self::default_timeout_kill(),
            max_deaths: Self::default_max_deaths(),
            down_signal: Self::default_down_signal(),
            user: None,
            group: None,
            notify: None,
            working_directory: None,
            umask: None,
            nice: None,
            oom_score_adjust: None,
            rlimits: ResourceLimits::default(),
            cgroup: CGroupSettings::default(),
        }
    }

    /// get the maximum time in milliseconds that this service might take
    /// before being considered "up"
    pub fn get_maximum_time(&self) -> u64 {
        if self.max_deaths == 0 {
            // Zero max_deaths means the script is not retried; no wait time needed
            return 0;
        }
        // Computed in u64: large timeouts multiplied by max_deaths overflow u32.
        // If it has failed self.max_deaths times, we don't need to wait until it gets
        // killed
        (self.timeout as u64 + self.timeout_kill as u64) * self.max_deaths as u64
            - self.timeout_kill as u64
    }
}
