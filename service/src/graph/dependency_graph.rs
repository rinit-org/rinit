use std::{
    collections::{
        HashMap,
        HashSet,
    },
    fs,
    io,
    path::{
        Path,
        PathBuf,
    },
};

use indexmap::IndexMap;
use serde::{
    Deserialize,
    Serialize,
};
use snafu::{
    ensure,
    OptionExt,
    ResultExt,
    Snafu,
};

use crate::{
    graph::Node,
    types::Service,
};

#[derive(Debug, Snafu, PartialEq, Eq)]
pub enum DependencyGraphError {
    #[snafu(display("found a cycle in the dependency graph"))]
    CycleFoundError,
    #[snafu(display(
        "service {service} does not have the same runlevel as its dependency {dependency}"
    ))]
    DependenciesMustHaveSameRunLevel { service: String, dependency: String },
    #[snafu(display("the dependency {} of service {} is missing", dependency, service))]
    DependenciesUnfulfilledError { service: String, dependency: String },
    #[snafu(display(
        "none of the alternatives {group:?} required by service {service} (requires-one) are present"
    ))]
    RequiresOneUnfulfilledError { service: String, group: Vec<String> },
    #[snafu(display("service {} is not enabled", service))]
    ServiceNotEnabled { service: String },
    #[snafu(display("service {service} is already enabled"))]
    ServiceAlreadyEnabled { service: String },
    #[snafu(display("service {service} was requested to be enabled but was not among the services provided"))]
    ServiceToEnableNotFound { service: String },
}

#[derive(Debug, Snafu)]
pub enum GraphFileError {
    #[snafu(display("unable to read the dependency graph from {}: {source}", path.display()))]
    ReadGraphFile { path: PathBuf, source: io::Error },
    #[snafu(display("unable to deserialize the dependency graph: {source}"))]
    DeserializeGraph { source: serde_json::Error },
    #[snafu(display("unable to serialize the dependency graph: {source}"))]
    SerializeGraph { source: serde_json::Error },
    #[snafu(display("unable to write the dependency graph to {}: {source}", path.display()))]
    WriteGraphFile { path: PathBuf, source: io::Error },
    #[snafu(display(
        "the dependency graph is corrupted: service {service} depends on missing service {dependency}"
    ))]
    CorruptGraph { service: String, dependency: String },
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct DependencyGraph {
    pub enabled_services: HashSet<String>,
    pub nodes: IndexMap<String, Node>,
}

enum Color {
    White,
    Gray,
    Black,
}

impl DependencyGraph {
    pub fn new() -> Self {
        DependencyGraph {
            enabled_services: HashSet::new(),
            nodes: IndexMap::new(),
        }
    }

    /// Load the graph stored at `path`, or an empty graph if no file exists.
    pub fn load(path: &Path) -> Result<Self, GraphFileError> {
        if !path.exists() {
            return Ok(Self::new());
        }
        let bytes = fs::read(path).context(ReadGraphFileSnafu { path })?;
        let graph: Self = serde_json::from_slice(&bytes).context(DeserializeGraphSnafu)?;
        graph.validate()?;
        Ok(graph)
    }

    /// Check that every hard dependency referenced by a node actually exists
    /// in the graph. The file can be hand-edited or come from an
    /// incompatible version, and every other method assumes this holds, so
    /// it must be caught here with a clear error rather than panicking deep
    /// inside a later graph operation.
    fn validate(&self) -> Result<(), GraphFileError> {
        for (name, node) in &self.nodes {
            for dep in node.service.dependencies() {
                ensure!(
                    self.nodes.contains_key(&dep) || Self::is_generated_dependency(&dep),
                    CorruptGraphSnafu {
                        service: name.clone(),
                        dependency: dep
                    }
                );
            }
        }
        Ok(())
    }

    /// Whether `name` names a dependency that a generator provides directly
    /// into the *live* graph rather than a node persisted here: fstab-derived
    /// mount services and the `local-fs` bundle (see `crate::fstab`) are
    /// (re)computed fresh on every startup/reload and deliberately never
    /// written to disk (so they always reflect the current `/etc/fstab`), so
    /// a `requires`/`dependencies` entry naming one is legitimately
    /// unresolvable here — it's resolved later, against the live graph.
    fn is_generated_dependency(name: &str) -> bool {
        name == crate::fstab::LOCAL_FS_BUNDLE
    }

    /// Persist the graph to `path` atomically (write to a temporary file in
    /// the same directory, then rename over the target), so that a crash
    /// mid-write can never leave a corrupt graph behind.
    pub fn save(
        &self,
        path: &Path,
    ) -> Result<(), GraphFileError> {
        let json = serde_json::to_vec(self).context(SerializeGraphSnafu)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).context(WriteGraphFileSnafu { path })?;
        }
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, json).context(WriteGraphFileSnafu { path: &tmp })?;
        fs::rename(&tmp, path).context(WriteGraphFileSnafu { path })?;
        Ok(())
    }
}

impl Default for DependencyGraph {
    fn default() -> Self {
        Self::new()
    }
}

type Result<T, E = DependencyGraphError> = std::result::Result<T, E>;

impl DependencyGraph {
    // services_to_enable nor services should have duplicates,
    // otherwise everything break
    pub fn add_services(
        &mut self,
        services_to_enable: Vec<String>,
        services: Vec<Service>,
    ) -> Result<()> {
        services_to_enable.iter().try_for_each(|service| {
            ensure!(
                !self.enabled_services.contains(service.as_str()),
                ServiceAlreadyEnabledSnafu { service }
            );
            Ok(())
        })?;

        // Work on a scratch copy so that a failed validation (missing
        // dependency, runlevel mismatch, cycle) leaves the graph untouched;
        // some checks can only run after the new nodes are in place.
        let mut new = self.clone();

        // Split the services into two different vectors
        // One that contains services that the graph doesn't have
        // The other contains services that are already inserted in the graph
        // This way we can optimize the addition of services
        let (new_services, existing_services) = services
            .into_iter()
            .partition(|service| !new.nodes.contains_key(service.name()));

        let index = new.nodes.len();
        new.add_nodes(new_services);
        let starting_index = if new.replace_existing_nodes(existing_services) {
            0
        } else {
            index
        };

        new.check_dependencies(starting_index)?;

        // Populate dependents for every newly added node's dependencies, not just the
        // ones named directly in services_to_enable. A service pulled in only
        // transitively (e.g. a dependency of a dependency) otherwise never gets a
        // dependents back-edge, so nothing can wait on it during shutdown.
        new.populate_dependents(&(index..new.nodes.len()).collect::<Vec<_>>());

        // Update enabled services set
        new.enabled_services.extend(services_to_enable.iter().cloned());

        let indices_to_enable = services_to_enable
            .iter()
            .map(|name| {
                new.nodes
                    .get_index_of(name)
                    .context(ServiceToEnableNotFoundSnafu { service: name.clone() })
            })
            .collect::<Result<Vec<_>>>()?;
        new.check_cycles(indices_to_enable)?;

        *self = new;
        Ok(())
    }

    fn add_nodes(
        &mut self,
        services: Vec<Service>,
    ) -> usize {
        let ret = self.nodes.len();
        self.nodes.reserve(services.len());
        for service in services {
            self.nodes
                .insert(service.name().to_string(), Node::new(service));
        }

        ret
    }

    // Get a vector of services that we know another instance of the same exists in
    // the graph If they are different, replace the old one with the new one
    // Return true when at last one has been modified
    fn replace_existing_nodes(
        &mut self,
        services: Vec<Service>,
    ) -> bool {
        let mut modified = false;
        for new_service in services {
            let (service_index, name, node) = self.nodes.get_full_mut(new_service.name()).unwrap();
            if node.service == new_service {
                continue;
            }

            let name = name.clone();
            // The services depending on this node don't change when its own
            // definition does; carry its dependents over to the new node
            let dependents = std::mem::take(&mut node.dependents);
            // Remove the back-edges registered on the old dependencies
            let old_dependencies = node.service.dependencies();
            let old_requires_one = node.service.requires_one().to_vec();
            for dep in old_dependencies {
                if let Some(dep_node) = self.nodes.get_mut(&dep) {
                    dep_node.remove_dependent(&name);
                }
            }
            for dep in old_requires_one {
                if let Some(dep_node) = self.nodes.get_mut(&dep) {
                    dep_node.remove_dependent(&name);
                }
            }

            let mut new_node = Node::new(new_service);
            new_node.dependents = dependents;
            self.nodes[service_index] = new_node;
            self.populate_dependents(&[service_index]);
            modified = true;
        }
        modified
    }

    fn populate_dependents(
        &mut self,
        services_index: &[usize],
    ) {
        services_index.iter().for_each(|index| {
            let (name, node) = self.nodes.get_index(*index).unwrap();
            let name = name.clone();
            let requires_one = node.service.requires_one().to_vec();
            // For a newly-added node this is always Some: check_dependencies already
            // validated it runs first. For a *replaced* node, populate_dependents runs
            // before check_dependencies (see replace_existing_nodes), so a dependency
            // named by the new definition but not present in the graph must be skipped
            // here rather than unwrapped; check_dependencies rejects the whole
            // operation right afterwards and reports it properly.
            for dep in node.service.dependencies() {
                if let Some(dep_node) = self.nodes.get_mut(&dep) {
                    dep_node.add_dependent(name.clone());
                }
            }
            // requires-one candidates are an OR-group: not every candidate
            // needs to exist, but any that do must not be torn down while
            // this service might still be relying on them.
            for dep in requires_one {
                if let Some(dep_node) = self.nodes.get_mut(&dep) {
                    dep_node.add_dependent(name.clone());
                }
            }
        });
    }

    fn check_dependencies(
        &self,
        from: usize,
    ) -> Result<()> {
        self.nodes
            .values()
            .skip(from)
            .try_for_each(|node| -> Result<()> {
                let runlevel = node.service.runlevel();
                node.service
                    .dependencies()
                    .iter()
                    .try_for_each(|dep| -> Result<()> {
                        ensure!(
                            self.has_service(dep) || Self::is_generated_dependency(dep),
                            DependenciesUnfulfilledSnafu {
                                service: node.name().to_owned(),
                                dependency: dep.to_owned()
                            }
                        );
                        // No node exists for a generated dependency (see
                        // is_generated_dependency), so there's nothing here
                        // to compare runlevels against; it's resolved
                        // entirely against the live graph instead.
                        if let Some(dep_node) = self.nodes.get(dep) {
                            ensure!(
                                dep_node.service.runlevel() == runlevel,
                                DependenciesMustHaveSameRunLevelSnafu {
                                    service: node.name(),
                                    dependency: dep
                                }
                            );
                        }
                        Ok(())
                    })?;

                let requires_one = node.service.requires_one();
                if !requires_one.is_empty() {
                    ensure!(
                        requires_one
                            .iter()
                            .any(|dep| self.has_service(dep) || Self::is_generated_dependency(dep)),
                        RequiresOneUnfulfilledSnafu {
                            service: node.name().to_owned(),
                            group: requires_one.to_vec(),
                        }
                    );
                    requires_one.iter().try_for_each(|dep| -> Result<()> {
                        if let Some(dep_node) = self.nodes.get(dep) {
                            ensure!(
                                dep_node.service.runlevel() == runlevel,
                                DependenciesMustHaveSameRunLevelSnafu {
                                    service: node.name(),
                                    dependency: dep
                                }
                            );
                        }
                        Ok(())
                    })?;
                }
                Ok(())
            })?;
        Ok(())
    }

    fn check_cycles(
        &self,
        services_to_enable: Vec<usize>,
    ) -> Result<()> {
        let mut colors: HashMap<usize, Color> = self
            .nodes
            .iter()
            .map(|(name, _node)| (self.nodes.get_index_of(name).unwrap(), Color::White))
            .collect();

        services_to_enable
            .iter()
            .try_for_each(|node| -> Result<()> { self.visit(&mut colors, *node) })?;

        Ok(())
    }

    fn visit(
        &self,
        colors: &mut HashMap<usize, Color>,
        node: usize,
    ) -> Result<()> {
        colors.insert(node, Color::Gray);

        let service = &self.nodes.get_index(node).unwrap().1.service;
        // requires-one candidates that exist are walked too (conservatively,
        // as if they were hard edges): the graph can't know at build time
        // which alternative will actually be picked at start time, so a
        // cycle through any candidate is treated as a real cycle.
        let edges: Vec<usize> = service
            .dependencies()
            .iter()
            .filter_map(|dep| self.nodes.get_index_of(dep))
            .chain(
                service
                    .requires_one()
                    .iter()
                    .filter_map(|dep| self.nodes.get_index_of(dep)),
            )
            .collect();

        edges.into_iter().try_for_each(|dep| -> Result<()> {
            match colors.get(&dep).unwrap() {
                Color::White => self.visit(colors, dep),
                Color::Gray => Err(DependencyGraphError::CycleFoundError {}),
                Color::Black => Ok(()),
            }
        })?;

        colors.insert(node, Color::Black);
        Ok(())
    }

    pub fn disable_services(
        &mut self,
        services: Vec<String>,
    ) -> Result<()> {
        services.iter().try_for_each(|service| -> Result<()> {
            ensure!(
                self.has_service(service),
                ServiceNotEnabledSnafu { service }
            );
            self.enabled_services.remove(service.as_str());
            if !self.is_node_required(service) {
                self.remove_node(service);
            }

            Ok(())
        })
    }

    // Removal is name-based: removing a node swaps another node into its
    // index, so an index held across a (possibly recursive) removal would
    // be stale.
    fn remove_node(
        &mut self,
        name: &str,
    ) {
        let Some(node) = self.nodes.swap_remove(name) else {
            // Already removed through another dependency chain
            return;
        };

        let mut deps = node.service.dependencies();
        deps.extend(node.service.requires_one().iter().cloned());

        for dep in &deps {
            if let Some(dep_node) = self.nodes.get_mut(dep) {
                dep_node.remove_dependent(name);
            }
        }
        for dep in &deps {
            if self.has_service(dep) && !self.is_node_required(dep) {
                self.remove_node(dep);
            }
        }
    }

    fn is_node_required(
        &self,
        name: &str,
    ) -> bool {
        self.enabled_services.contains(name)
            || self.nodes.get(name).is_some_and(Node::has_dependents)
    }

    #[inline]
    fn has_service(
        &self,
        name: &str,
    ) -> bool {
        self.nodes.contains_key(name)
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::types::*;

    fn create_new_service(
        name: &str,
        options: ServiceOptions,
    ) -> Service {
        Service::Oneshot(Oneshot {
            name: name.to_string(),
            start: Script::new(ScriptPrefix::Bash, "exit 0".to_string()),
            stop: None,
            options,
            environment: ScriptEnvironment::new(),
        })
    }

    #[test]
    fn add_services_to_empty_graph() {
        let mut graph = DependencyGraph::new();

        graph
            .add_services(
                vec!["foo".to_string()],
                vec![create_new_service("foo", ServiceOptions::new())],
            )
            .unwrap();
        assert_eq!(graph.nodes.len(), 1);
    }

    #[test]
    fn add_service_with_dependency() {
        let mut graph = DependencyGraph::new();

        graph
            .add_services(
                vec!["foo".to_string()],
                vec![
                    create_new_service("foo", {
                        let mut options = ServiceOptions::new();
                        options.dependencies = vec!["bar".to_string()];
                        options
                    }),
                    create_new_service("bar", ServiceOptions::new()),
                ],
            )
            .unwrap();
        assert_eq!(graph.nodes.len(), 2);
    }

    #[test]
    fn add_service_with_multiple_dependencies() {
        let mut graph = DependencyGraph::new();

        graph
            .add_services(
                vec!["foobar".to_string()],
                vec![
                    create_new_service("foobar", {
                        let mut options = ServiceOptions::new();
                        options.dependencies = vec!["bar".to_string(), "foo".to_string()];
                        options
                    }),
                    create_new_service("bar", ServiceOptions::new()),
                    create_new_service("foo", ServiceOptions::new()),
                ],
            )
            .unwrap();
        assert_eq!(graph.nodes.len(), 3);
    }

    #[test]
    fn add_service_with_duplicated_services() {
        let mut graph = DependencyGraph::new();

        graph
            .add_services(
                vec!["foo".to_string()],
                vec![create_new_service("foo", ServiceOptions::new())],
            )
            .unwrap();

        graph
            .add_services(
                vec!["bar".to_string()],
                vec![
                    create_new_service("foo", ServiceOptions::new()),
                    create_new_service("bar", {
                        let mut options = ServiceOptions::new();
                        options.dependencies = vec!["foo".to_string()];
                        options
                    }),
                ],
            )
            .unwrap();
        assert_eq!(graph.nodes.len(), 2);
    }

    #[test]
    fn add_service_with_unfulfilled_dependency() {
        let mut graph = DependencyGraph::new();

        let res = graph.add_services(
            vec!["foo".to_string()],
            vec![create_new_service("foo", {
                let mut options = ServiceOptions::new();
                options.dependencies = vec!["bar".to_string()];
                options
            })],
        );
        assert!(res.is_err());
        assert_eq!(
            res,
            Err(DependencyGraphError::DependenciesUnfulfilledError {
                dependency: "bar".to_string(),
                service: "foo".to_string()
            })
        );
    }

    #[test]
    fn add_services_with_cycle() {
        let mut graph = DependencyGraph::new();

        let res = graph.add_services(
            vec!["foo".to_string()],
            vec![
                create_new_service("foo", {
                    let mut options = ServiceOptions::new();
                    options.dependencies = vec!["bar".to_string()];
                    options
                }),
                create_new_service("bar", {
                    let mut options = ServiceOptions::new();
                    options.dependencies = vec!["foo".to_string()];
                    options
                }),
            ],
        );

        assert!(res.is_err());
        assert_eq!(res, Err(DependencyGraphError::CycleFoundError));
    }

    #[test]
    fn disable_service() {
        let mut graph = DependencyGraph::new();

        graph
            .add_services(
                vec!["foo".to_string()],
                vec![create_new_service("foo", ServiceOptions::new())],
            )
            .unwrap();

        graph.disable_services(vec!["foo".to_string()]).unwrap();
        assert_eq!(graph.nodes.len(), 0);
    }

    #[test]
    fn disable_service_with_dependency() {
        let mut graph = DependencyGraph::new();

        graph
            .add_services(
                vec!["foo".to_string()],
                vec![
                    create_new_service("foo", {
                        let mut options = ServiceOptions::new();
                        options.dependencies = vec!["bar".to_string()];
                        options
                    }),
                    create_new_service("bar", ServiceOptions::new()),
                ],
            )
            .unwrap();

        graph.disable_services(vec!["foo".to_string()]).unwrap();
        assert_eq!(graph.nodes.len(), 0);
    }

    fn create_new_service_with_script(
        name: &str,
        execute: &str,
    ) -> Service {
        Service::Oneshot(Oneshot {
            name: name.to_string(),
            start: Script::new(ScriptPrefix::Bash, execute.to_string()),
            stop: None,
            options: ServiceOptions::new(),
            environment: ScriptEnvironment::new(),
        })
    }

    #[test]
    fn failed_add_services_leaves_graph_untouched() {
        let mut graph = DependencyGraph::new();
        graph
            .add_services(
                vec!["foo".to_string()],
                vec![create_new_service("foo", ServiceOptions::new())],
            )
            .unwrap();

        // A cycle is only detected after the nodes have been merged in;
        // the failure must not leave the new nodes behind
        let res = graph.add_services(
            vec!["a".to_string()],
            vec![
                create_new_service("a", {
                    let mut options = ServiceOptions::new();
                    options.dependencies = vec!["b".to_string()];
                    options
                }),
                create_new_service("b", {
                    let mut options = ServiceOptions::new();
                    options.dependencies = vec!["a".to_string()];
                    options
                }),
            ],
        );
        assert_eq!(res, Err(DependencyGraphError::CycleFoundError));

        assert_eq!(graph.nodes.len(), 1);
        assert!(graph.nodes.get("foo").is_some());
        assert_eq!(graph.enabled_services.len(), 1);
    }

    #[test]
    fn replace_existing_nodes_replaces_all_and_keeps_dependents() {
        let mut graph = DependencyGraph::new();
        graph
            .add_services(
                vec!["top".to_string()],
                vec![
                    create_new_service("top", {
                        let mut options = ServiceOptions::new();
                        options.dependencies = vec!["bar".to_string(), "foo".to_string()];
                        options
                    }),
                    create_new_service_with_script("bar", "exit 0"),
                    create_new_service_with_script("foo", "exit 0"),
                ],
            )
            .unwrap();

        // Re-enable another service whose parsed set carries changed
        // definitions of both existing dependencies
        graph
            .add_services(
                vec!["other".to_string()],
                vec![
                    create_new_service("other", {
                        let mut options = ServiceOptions::new();
                        options.dependencies = vec!["bar".to_string(), "foo".to_string()];
                        options
                    }),
                    create_new_service_with_script("bar", "exit 1"),
                    create_new_service_with_script("foo", "exit 1"),
                ],
            )
            .unwrap();

        // Every changed service must have been replaced, not just the first
        for service in ["bar", "foo"] {
            let Service::Oneshot(oneshot) = &graph.nodes.get(service).unwrap().service else {
                panic!("expected a Oneshot");
            };
            assert_eq!(oneshot.start.execute, "exit 1", "{service} was not replaced");
            // The replaced node must keep the back-edges from its dependents
            let dependents = &graph.nodes.get(service).unwrap().dependents;
            assert!(dependents.contains("top"), "{service} lost dependent top");
            assert!(dependents.contains("other"), "{service} lost dependent other");
        }
    }

    #[test]
    fn disable_service_keeps_other_keys_intact() {
        let mut graph = DependencyGraph::new();
        graph
            .add_services(
                vec!["foo".to_string()],
                vec![create_new_service("foo", ServiceOptions::new())],
            )
            .unwrap();
        graph
            .add_services(
                vec!["bar".to_string()],
                vec![create_new_service("bar", ServiceOptions::new())],
            )
            .unwrap();

        // "foo" is at index 0; removing it swaps "bar" into its slot
        graph.disable_services(vec!["foo".to_string()]).unwrap();

        assert_eq!(graph.nodes.len(), 1);
        assert!(graph.nodes.get("foo").is_none());
        let bar = graph
            .nodes
            .get("bar")
            .expect("bar must still be reachable under its own name");
        assert_eq!(bar.name(), "bar");
        // bar keeps its enabled flag
        assert!(graph.enabled_services.contains("bar"));
    }

    #[test]
    fn services_with_different_runlevel() {
        let mut graph = DependencyGraph::new();

        assert_eq!(
            graph
                .add_services(
                    vec!["foo".to_string()],
                    vec![
                        create_new_service("foo", {
                            let mut options = ServiceOptions::new();
                            options.dependencies = vec!["bar".to_string()];
                            options
                        }),
                        create_new_service("bar", {
                            use crate::types::RunLevel;
                            let mut options = ServiceOptions::new();
                            options.runlevel = RunLevel::Boot;
                            options
                        }),
                    ],
                )
                .unwrap_err(),
            DependencyGraphError::DependenciesMustHaveSameRunLevel {
                service: "foo".to_string(),
                dependency: "bar".to_string()
            }
        );
    }

    #[test]
    fn requires_is_enforced_like_dependencies() {
        let mut graph = DependencyGraph::new();

        let res = graph.add_services(
            vec!["foo".to_string()],
            vec![create_new_service("foo", {
                let mut options = ServiceOptions::new();
                options.requires = vec!["bar".to_string()];
                options
            })],
        );
        assert_eq!(
            res,
            Err(DependencyGraphError::DependenciesUnfulfilledError {
                dependency: "bar".to_string(),
                service: "foo".to_string()
            })
        );

        graph
            .add_services(
                vec!["foo".to_string()],
                vec![
                    create_new_service("foo", {
                        let mut options = ServiceOptions::new();
                        options.requires = vec!["bar".to_string()];
                        options
                    }),
                    create_new_service("bar", ServiceOptions::new()),
                ],
            )
            .unwrap();
        assert_eq!(graph.nodes.len(), 2);
        // requires also participates in shutdown ordering, same as dependencies
        assert!(graph.nodes.get("bar").unwrap().dependents.contains("foo"));
    }

    #[test]
    fn requires_one_fails_when_no_candidate_exists() {
        let mut graph = DependencyGraph::new();

        let res = graph.add_services(
            vec!["foo".to_string()],
            vec![create_new_service("foo", {
                let mut options = ServiceOptions::new();
                options.requires_one = vec!["bar".to_string(), "baz".to_string()];
                options
            })],
        );
        assert_eq!(
            res,
            Err(DependencyGraphError::RequiresOneUnfulfilledError {
                service: "foo".to_string(),
                group: vec!["bar".to_string(), "baz".to_string()],
            })
        );
    }

    #[test]
    fn replacing_a_node_with_a_missing_dependency_errors_instead_of_panicking() {
        let mut graph = DependencyGraph::new();
        graph
            .add_services(
                vec!["top".to_string()],
                vec![
                    create_new_service("top", {
                        let mut options = ServiceOptions::new();
                        options.dependencies = vec!["foo".to_string()];
                        options
                    }),
                    create_new_service("foo", ServiceOptions::new()),
                ],
            )
            .unwrap();

        // Re-enabling another service whose set redefines "foo" to depend on
        // something that doesn't exist must be rejected by check_dependencies
        // while replacing the node, not panic while populating dependents
        // (populate_dependents runs before check_dependencies on this path).
        let res = graph.add_services(
            vec!["other".to_string()],
            vec![
                create_new_service("other", ServiceOptions::new()),
                create_new_service("foo", {
                    let mut options = ServiceOptions::new();
                    options.dependencies = vec!["missing".to_string()];
                    options
                }),
            ],
        );
        assert_eq!(
            res,
            Err(DependencyGraphError::DependenciesUnfulfilledError {
                service: "foo".to_string(),
                dependency: "missing".to_string(),
            })
        );
    }

    #[test]
    fn requires_one_is_satisfied_by_a_single_candidate() {
        let mut graph = DependencyGraph::new();

        graph
            .add_services(
                vec!["foo".to_string()],
                vec![
                    create_new_service("foo", {
                        let mut options = ServiceOptions::new();
                        options.requires_one = vec!["bar".to_string(), "baz".to_string()];
                        options
                    }),
                    // Only "baz" is present; "bar" is never installed
                    create_new_service("baz", ServiceOptions::new()),
                ],
            )
            .unwrap();
        assert_eq!(graph.nodes.len(), 2);
        assert!(graph.nodes.get("baz").unwrap().dependents.contains("foo"));
    }

    #[test]
    fn requires_local_fs_is_satisfied_without_a_corresponding_node() {
        // "local-fs" is generated straight into the live graph at startup
        // (svc/src/live_service_graph.rs) and deliberately never persisted
        // to disk, so a plain on-disk DependencyGraph can never contain a
        // node for it — depending on it must still be accepted here.
        let mut graph = DependencyGraph::new();
        graph
            .add_services(
                vec!["foo".to_string()],
                vec![create_new_service("foo", {
                    let mut options = ServiceOptions::new();
                    options.requires = vec![crate::fstab::LOCAL_FS_BUNDLE.to_string()];
                    options
                })],
            )
            .unwrap();
        assert_eq!(graph.nodes.len(), 1);
    }

    #[test]
    fn reloading_a_graph_that_depends_on_local_fs_is_not_treated_as_corrupt() {
        // The "local-fs" edge above gets persisted as part of "foo"'s own
        // definition even though no "local-fs" node exists; validate() (run
        // on every load) must not reject that as a corrupt/missing
        // dependency, or the file would become permanently unloadable.
        let mut graph = DependencyGraph::new();
        graph
            .add_services(
                vec!["foo".to_string()],
                vec![create_new_service("foo", {
                    let mut options = ServiceOptions::new();
                    options.requires = vec![crate::fstab::LOCAL_FS_BUNDLE.to_string()];
                    options
                })],
            )
            .unwrap();

        let json = serde_json::to_vec(&graph).unwrap();
        let reloaded: DependencyGraph = serde_json::from_slice(&json).unwrap();
        assert!(reloaded.validate().is_ok());
    }
}
