use serde::{
    Deserialize,
    Serialize,
};

use super::*;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum Service {
    Bundle(Bundle),
    Longrun(Longrun),
    Oneshot(Oneshot),
    Virtual(Virtual),
}

impl Service {
    pub fn name(&self) -> &str {
        match &self {
            Self::Bundle(bundle) => &bundle.name,
            Self::Longrun(longrun) => &longrun.name,
            Self::Oneshot(oneshot) => &oneshot.name,
            Self::Virtual(virtual_service) => &virtual_service.name,
        }
    }

    /// The set of services that must be up before this one starts, and that
    /// this one waits on/blocks on during shutdown. `requires` is a hard
    /// dependency exactly like `dependencies` (same graph edges, same
    /// ordering, same start/stop enforcement) — it exists as a separate
    /// service-file key purely so authors can spell it however reads best,
    /// not because it behaves differently.
    pub fn dependencies(&self) -> Vec<String> {
        match &self {
            Self::Bundle(bundle) => bundle.options.contents.clone(),
            Self::Longrun(longrun) => {
                merge_unique(&longrun.options.dependencies, &longrun.options.requires)
            }
            Self::Oneshot(oneshot) => {
                merge_unique(&oneshot.options.dependencies, &oneshot.options.requires)
            }
            Self::Virtual(_virtual_service) => Vec::new(),
        }
    }

    /// Alternative groups: for each group, at least one of the named
    /// services must come up before this one starts. Unlike
    /// [`Service::dependencies`], a missing or failed candidate is only
    /// fatal if every candidate in its group is missing/failed.
    pub fn requires_one(&self) -> &[String] {
        match &self {
            Self::Bundle(_) => &[],
            Self::Longrun(longrun) => &longrun.options.requires_one,
            Self::Oneshot(oneshot) => &oneshot.options.requires_one,
            Self::Virtual(_virtual_service) => &[],
        }
    }

    pub fn should_start(&self) -> bool {
        match &self {
            Service::Bundle(_) => false,
            Service::Longrun(longrun) => longrun.options.autostart,
            Service::Oneshot(oneshot) => oneshot.options.autostart,
            Service::Virtual(_) => false,
        }
    }

    pub fn runlevel(&self) -> RunLevel {
        match &self {
            Service::Bundle(bundle) => bundle.options.runlevel,
            Service::Longrun(longrun) => longrun.options.runlevel,
            Service::Oneshot(oneshot) => oneshot.options.runlevel,
            // Virtual services are always in the Default runlevel; their
            // concrete providers carry their own runlevel.
            Service::Virtual(_) => RunLevel::Default,
        }
    }
}

/// `a` followed by every element of `b` not already present in `a`,
/// preserving order. Used to fold `requires` into `dependencies` without
/// creating duplicate graph edges when a name appears in both.
fn merge_unique(
    a: &[String],
    b: &[String],
) -> Vec<String> {
    let mut merged = a.to_vec();
    for item in b {
        if !merged.contains(item) {
            merged.push(item.clone());
        }
    }
    merged
}
