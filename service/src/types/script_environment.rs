use serde::{
    Deserialize,
    Serialize,
};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ScriptEnvironment {
    #[serde(default)]
    pub contents: Vec<(String, String)>,
    /// Paths to environment files (loaded at process start).
    /// Each file is parsed as KEY=VALUE lines; later entries override earlier.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environment_files: Vec<String>,
}

impl ScriptEnvironment {
    pub fn new() -> ScriptEnvironment {
        ScriptEnvironment {
            contents: Vec::new(),
            environment_files: Vec::new(),
        }
    }

    pub fn add(
        &mut self,
        key: &str,
        value: String,
    ) {
        self.contents.push((String::from(key), value));
    }

    pub fn add_environment_file(
        &mut self,
        path: String,
    ) {
        self.environment_files.push(path);
    }

    pub fn is_empty(&self) -> bool {
        self.contents.is_empty() && self.environment_files.is_empty()
    }
}

impl Default for ScriptEnvironment {
    fn default() -> Self {
        Self::new()
    }
}
