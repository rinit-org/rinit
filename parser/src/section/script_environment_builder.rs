use std::collections::HashMap;

use rinit_service::types::ScriptEnvironment;
use snafu::{
    ensure,
    ResultExt,
    Snafu,
};
use snailquote::{
    unescape,
    UnescapeError,
};

use super::{
    ArrayParserSnafu,
    DuplicateFieldSnafu,
    SectionBuilder,
    SectionBuilderError,
};
use crate::{
    is_empty_line::is_empty_line,
    parse_section::parse_section,
    ArrayParser,
};

/// The one key in `[env]` that isn't taken as a literal environment
/// variable name: it holds the list of `EnvironmentFile`-style paths
/// loaded at process start (see `ScriptEnvironment::environment_files`).
const ENVIRONMENT_FILES_KEY: &str = "environment_files";

#[derive(Snafu, Debug)]
pub enum ScriptEnvironmentBuilderError {
    #[snafu(display("{source}"))]
    UnescapeError { source: UnescapeError },
}

pub struct ScriptEnvironmentBuilder {
    pub environment: Option<Result<ScriptEnvironment, ScriptEnvironmentBuilderError>>,
}

type Result<T, E = ScriptEnvironmentBuilderError> = std::result::Result<T, E>;

impl ScriptEnvironmentBuilder {
    pub fn new() -> Self {
        Self { environment: None }
    }
}

impl SectionBuilder for ScriptEnvironmentBuilder {
    fn parse_until_next_section<'a>(
        &mut self,
        lines: &'a [&'a str],
    ) -> Result<&'a [&'a str], SectionBuilderError> {
        let mut next_section: &'a [&str] = &[];
        let mut env: Result<ScriptEnvironment, ScriptEnvironmentBuilderError> =
            Ok(ScriptEnvironment::new());
        let mut environment_files_seen = false;
        let mut array_parser: Option<ArrayParser> = None;
        for (index, line) in lines.iter().enumerate() {
            if let Some(parser) = array_parser.as_mut() {
                parser.parse_line(line).context(ArrayParserSnafu {
                    field: ENVIRONMENT_FILES_KEY.to_owned(),
                })?;
                if parser.is_parsing {
                    continue;
                }
                let values = array_parser.take().unwrap().get_values().context(ArrayParserSnafu {
                    field: ENVIRONMENT_FILES_KEY.to_owned(),
                })?;
                if let Ok(env) = env.as_mut() {
                    env.environment_files = values;
                }
                continue;
            }

            let trimmed = line.trim();
            if is_empty_line(trimmed) {
                continue;
            } else if parse_section(line).is_some() {
                next_section = &lines[index..];
                break;
            } else if let Some((key, _)) = trimmed.split_once('=') {
                if key.trim() == ENVIRONMENT_FILES_KEY {
                    ensure!(
                        !environment_files_seen,
                        DuplicateFieldSnafu {
                            field: ENVIRONMENT_FILES_KEY.to_owned()
                        }
                    );
                    environment_files_seen = true;
                    let mut parser = ArrayParser::new();
                    let started = parser.start_parsing(trimmed).context(ArrayParserSnafu {
                        field: ENVIRONMENT_FILES_KEY.to_owned(),
                    })?;
                    if started {
                        if parser.is_parsing {
                            array_parser = Some(parser);
                        } else if let Ok(env) = env.as_mut() {
                            env.environment_files = parser.get_values().context(ArrayParserSnafu {
                                field: ENVIRONMENT_FILES_KEY.to_owned(),
                            })?;
                        }
                    }
                    continue;
                }

                let (key, value) = line.split_once('=').unwrap();
                let key = key.trim();
                let value = value.trim();
                // Once `env` holds an error, keep it: overwriting it with Ok
                // here would panic below on the next `.unwrap()` once a
                // later line parses successfully after an earlier one failed
                match unescape(value).with_context(|_| UnescapeSnafu {}) {
                    Ok(value) => {
                        if let Ok(env) = env.as_mut() {
                            env.add(key, value);
                        }
                    }
                    Err(e) => env = Err(e),
                }
            }
        }
        self.environment = Some(env);
        Ok(next_section)
    }

    fn build(
        &mut self,
        _values: &mut HashMap<&'static str, String>,
        _array_values: &mut HashMap<&'static str, Vec<String>>,
        _code_values: &mut HashMap<&'static str, String>,
    ) {
        // We are using a custom implementation of parse_until_next_section instead of
        // the default one defined in the trait
        unreachable!();
    }

    fn get_fields(&self) -> &'static [&'static str] {
        &[]
    }

    fn get_array_fields(&self) -> &'static [&'static str] {
        &[]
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
        let mut builder = ScriptEnvironmentBuilder::new();
        assert!(
            builder
                .parse_until_next_section(&["MYENV = \"MYVAL\""])
                .unwrap()
                .is_empty()
        );

        let env = builder.environment.unwrap().unwrap();
        assert_eq!(
            env.contents.iter().find(|(k, _v)| k == "MYENV").unwrap(),
            &("MYENV".to_string(), "MYVAL".to_string())
        );
    }

    #[test]
    fn parse_environment_files() {
        let mut builder = ScriptEnvironmentBuilder::new();
        assert!(
            builder
                .parse_until_next_section(&[
                    "MYENV = hello",
                    "environment_files = [ /etc/foo.env /etc/bar.env ]"
                ])
                .unwrap()
                .is_empty()
        );

        let env = builder.environment.unwrap().unwrap();
        assert_eq!(
            env.environment_files,
            vec!["/etc/foo.env".to_string(), "/etc/bar.env".to_string()]
        );
        assert_eq!(
            env.contents.iter().find(|(k, _v)| k == "MYENV").unwrap(),
            &("MYENV".to_string(), "hello".to_string())
        );
    }

    #[test]
    fn parse_environment_files_multiline() {
        let mut builder = ScriptEnvironmentBuilder::new();
        assert!(
            builder
                .parse_until_next_section(&[
                    "environment_files = [",
                    "    /etc/foo.env",
                    "    /etc/bar.env",
                    "]"
                ])
                .unwrap()
                .is_empty()
        );

        let env = builder.environment.unwrap().unwrap();
        assert_eq!(
            env.environment_files,
            vec!["/etc/foo.env".to_string(), "/etc/bar.env".to_string()]
        );
    }

    #[test]
    fn invalid_escape_then_valid_line_does_not_panic() {
        let mut builder = ScriptEnvironmentBuilder::new();
        let res = builder.parse_until_next_section(&["BAD = \"a\\", "GOOD = fine"]);
        assert!(res.is_ok());
        assert!(builder.environment.unwrap().is_err());
    }

    #[test]
    fn duplicate_environment_files_is_an_error() {
        let mut builder = ScriptEnvironmentBuilder::new();
        let res = builder.parse_until_next_section(&[
            "environment_files = [ /etc/foo.env ]",
            "environment_files = [ /etc/bar.env ]",
        ]);
        assert!(res.is_err());
    }
}
