use std::{
    collections::HashMap,
    convert::TryInto,
    num::ParseIntError,
};

use nix::sys::signal::Signal;
use rinit_service::types::{
    CGroupSettings,
    InvalidScriptPrefixError,
    RLimit,
    ResourceLimits,
    Script,
};
use snafu::{
    OptionExt,
    ResultExt,
    Snafu,
};

use super::SectionBuilder;

#[derive(Snafu, Debug)]
pub enum ScriptBuilderError {
    #[snafu(display("no prefix found"))]
    NoPrefixFound,
    #[snafu(display("failed conversion to integer for key {}", key))]
    InvalidInteger { key: String, source: ParseIntError },
    #[snafu(display("{}", source))]
    InvalidPrefix { source: InvalidScriptPrefixError },
    #[snafu(display("invalid signal"))]
    InvalidSignal { source: nix::Error },
    #[snafu(display("no execute found"))]
    NoExecuteFound,
}

pub struct ScriptBuilder {
    pub script: Option<Result<Script, ScriptBuilderError>>,
}

type Result<T, E = ScriptBuilderError> = std::result::Result<T, E>;

impl ScriptBuilder {
    pub fn new() -> Self {
        ScriptBuilder { script: None }
    }
}

fn get_int_or_default<T>(
    values: &mut HashMap<&'static str, String>,
    key: &'static str,
    default: T,
) -> Result<T, ScriptBuilderError>
where
    T: std::str::FromStr<Err = ParseIntError>,
{
    values
        .remove(key)
        .map_or(Ok(default), |value| value.parse())
        .with_context(|_| {
            InvalidIntegerSnafu {
                key: key.to_string(),
            }
        })
}

fn get_opt_int<T>(
    values: &mut HashMap<&'static str, String>,
    key: &'static str,
) -> Result<Option<T>, ScriptBuilderError>
where
    T: std::str::FromStr<Err = ParseIntError>,
{
    values
        .remove(key)
        .map(|value| value.parse())
        .transpose()
        .with_context(|_| {
            InvalidIntegerSnafu {
                key: key.to_string(),
            }
        })
}

/// Parse one side of a `soft[:hard]` rlimit value; "infinity" maps to
/// `RLIM_INFINITY`, which is `u64::MAX` on Linux.
fn parse_rlimit_value(value: &str) -> Result<u64, ParseIntError> {
    if value == "infinity" {
        Ok(u64::MAX)
    } else {
        value.parse()
    }
}

fn get_rlimit(
    values: &mut HashMap<&'static str, String>,
    key: &'static str,
) -> Result<Option<RLimit>, ScriptBuilderError> {
    values
        .remove(key)
        .map(|value| -> Result<RLimit, ParseIntError> {
            let (soft, hard) = match value.split_once(':') {
                Some((soft, hard)) => (parse_rlimit_value(soft)?, parse_rlimit_value(hard)?),
                None => {
                    let limit = parse_rlimit_value(&value)?;
                    (limit, limit)
                }
            };
            Ok(RLimit { soft, hard })
        })
        .transpose()
        .with_context(|_| {
            InvalidIntegerSnafu {
                key: key.to_string(),
            }
        })
}

/// Parse a cgroup v2 control value; "infinity"/"max" map to `u64::MAX`,
/// matching cgroup v2's own "max" spelling for unlimited.
fn get_cgroup_value(
    values: &mut HashMap<&'static str, String>,
    key: &'static str,
) -> Result<Option<u64>, ScriptBuilderError> {
    values
        .remove(key)
        .map(|value| -> Result<u64, ParseIntError> {
            if value == "infinity" || value == "max" {
                Ok(u64::MAX)
            } else {
                value.parse()
            }
        })
        .transpose()
        .with_context(|_| {
            InvalidIntegerSnafu {
                key: key.to_string(),
            }
        })
}

impl SectionBuilder for ScriptBuilder {
    fn build(
        &mut self,
        values: &mut HashMap<&'static str, String>,
        _array_values: &mut HashMap<&'static str, Vec<String>>,
        code_values: &mut HashMap<&'static str, String>,
    ) {
        self.script = Some(
            (move |values: &mut HashMap<&'static str, String>| -> Result<Script, ScriptBuilderError> {
                let prefix = values
                    .remove("prefix")
                    .with_context(|| NoPrefixFoundSnafu)?
                    .try_into()
                    .with_context(|_| InvalidPrefixSnafu)?;
                let execute = code_values
                    .remove("execute")
                    .with_context(|| NoExecuteFoundSnafu)?;
                let timeout =
                    get_int_or_default(values, "timeout", Script::DEFAULT_TIMEOUT)?;
                let timeout_kill = get_int_or_default(
                    values,
                    "timeout_kill",
                    Script::DEFAULT_TIMEOUT_KILL,
                )?;
                let max_deaths = get_int_or_default(
                    values,
                    "max_deaths",
                    Script::DEFAULT_MAX_DEATHS,
                )?;
                let down_signal = values
                    .remove("down_signal")
                    .map_or(Ok(Script::DEFAULT_DOWN_SIGNAL), |down_signal| down_signal.parse::<Signal>().map(|sig| sig as i32))
                    .with_context(|_| InvalidSignalSnafu)?;

                let user = values.remove("user");
                let group = values.remove("group");
                let notify = values
                    .remove("notify")
                    .map_or(Ok(None), |notify| {
                        notify.parse::<u8>().map(Some)
                    })
                    .with_context(|_| {
                        InvalidIntegerSnafu {
                            key: "notify".to_string(),
                        }
                    })?;
                let working_directory = values.remove("working_directory");
                let umask = values
                    .remove("umask")
                    .map(|value| u32::from_str_radix(&value, 8))
                    .transpose()
                    .with_context(|_| {
                        InvalidIntegerSnafu {
                            key: "umask".to_string(),
                        }
                    })?;
                let nice = get_opt_int(values, "nice")?;
                let oom_score_adjust = get_opt_int(values, "oom_score_adjust")?;
                let rlimits = ResourceLimits {
                    nofile: get_rlimit(values, "rlimit_nofile")?,
                    nproc: get_rlimit(values, "rlimit_nproc")?,
                    core: get_rlimit(values, "rlimit_core")?,
                    r#as: get_rlimit(values, "rlimit_as")?,
                };
                let cgroup = CGroupSettings {
                    cpu_weight: get_cgroup_value(values, "cpu_weight")?,
                    memory_max: get_cgroup_value(values, "memory_max")?,
                    memory_high: get_cgroup_value(values, "memory_high")?,
                    tasks_max: get_cgroup_value(values, "tasks_max")?,
                    io_weight: get_cgroup_value(values, "io_weight")?,
                };
                Ok(Script {
                    prefix,
                    execute,
                    timeout,
                    timeout_kill,
                    max_deaths,
                    down_signal,
                    user,
                    group,
                    notify,
                    working_directory,
                    umask,
                    nice,
                    oom_score_adjust,
                    rlimits,
                    cgroup,
                })
            })(values),
        );
    }

    fn get_fields(&self) -> &'static [&'static str] {
        &[
            "prefix",
            "timeout",
            "timeout_kill",
            "max_deaths",
            "down_signal",
            "user",
            "group",
            "notify",
            "working_directory",
            "umask",
            "nice",
            "oom_score_adjust",
            "rlimit_nofile",
            "rlimit_nproc",
            "rlimit_core",
            "rlimit_as",
            "cpu_weight",
            "memory_max",
            "memory_high",
            "tasks_max",
            "io_weight",
        ]
    }

    fn get_array_fields(&self) -> &'static [&'static str] {
        &[]
    }

    fn get_code_fields(&self) -> &'static [&'static str] {
        &["execute"]
    }
}

#[cfg(test)]
mod test {
    use rinit_service::types::ScriptPrefix;

    use super::*;

    #[test]
    fn parse_script() {
        let mut builder = ScriptBuilder::new();
        assert!(
            builder
                .parse_until_next_section(&["prefix = bash", "execute = (", "    exit 0", ")",])
                .unwrap()
                .is_empty()
        );

        let script = builder.script.unwrap().unwrap();
        assert_eq!(script.prefix, ScriptPrefix::Bash);
        assert_eq!(script.execute, "    exit 0\n".to_string());
    }

    #[test]
    fn parse_resource_options() {
        let mut builder = ScriptBuilder::new();
        assert!(
            builder
                .parse_until_next_section(&[
                    "prefix = bash",
                    "execute = (",
                    "    exit 0",
                    ")",
                    "working_directory = /var/lib/app",
                    "umask = 027",
                    "nice = -5",
                    "oom_score_adjust = -500",
                    "rlimit_nofile = 1024:4096",
                    "rlimit_nproc = 64",
                    "rlimit_core = 0",
                    "rlimit_as = infinity",
                ])
                .unwrap()
                .is_empty()
        );

        let script = builder.script.unwrap().unwrap();
        assert_eq!(script.working_directory, Some("/var/lib/app".to_string()));
        assert_eq!(script.umask, Some(0o027));
        assert_eq!(script.nice, Some(-5));
        assert_eq!(script.oom_score_adjust, Some(-500));
        assert_eq!(
            script.rlimits.nofile,
            Some(RLimit { soft: 1024, hard: 4096 })
        );
        assert_eq!(script.rlimits.nproc, Some(RLimit { soft: 64, hard: 64 }));
        assert_eq!(script.rlimits.core, Some(RLimit { soft: 0, hard: 0 }));
        assert_eq!(
            script.rlimits.r#as,
            Some(RLimit { soft: u64::MAX, hard: u64::MAX })
        );
    }

    #[test]
    fn parse_cgroup_options() {
        let mut builder = ScriptBuilder::new();
        assert!(
            builder
                .parse_until_next_section(&[
                    "prefix = bash",
                    "execute = (",
                    "    exit 0",
                    ")",
                    "cpu_weight = 200",
                    "memory_max = 1073741824",
                    "memory_high = infinity",
                    "tasks_max = max",
                    "io_weight = 50",
                ])
                .unwrap()
                .is_empty()
        );

        let script = builder.script.unwrap().unwrap();
        assert_eq!(script.cgroup.cpu_weight, Some(200));
        assert_eq!(script.cgroup.memory_max, Some(1073741824));
        assert_eq!(script.cgroup.memory_high, Some(u64::MAX));
        assert_eq!(script.cgroup.tasks_max, Some(u64::MAX));
        assert_eq!(script.cgroup.io_weight, Some(50));
    }
}
