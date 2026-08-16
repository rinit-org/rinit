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
    #[snafu(display("service {} is not enabled", service))]
    ServiceNotEnabled { service: String },
    #[snafu(display("service {service} is already enabled"))]
    ServiceAlreadyEnabled { service: String },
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
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct DependencyGraph {
    pub enabled_services: HashSet<usize>,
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
        serde_json::from_slice(&bytes).context(DeserializeGraphSnafu)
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
            if let Some(index) = &self.nodes.get_index_of(service) {
                ensure!(
                    !self.enabled_services.contains(index),
                    ServiceAlreadyEnabledSnafu { service }
                );
            }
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
        services_to_enable.iter().for_each(|service| {
            let index = new.nodes.get_index_of(service).unwrap();
            new.enabled_services.insert(index);
        });

        new.check_cycles(
            services_to_enable
                .iter()
                .map(|name| new.nodes.get_index_of(name).unwrap())
                .collect(),
        )?;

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
            let old_dependencies = node.service.dependencies().to_owned();
            for dep in old_dependencies {
                self.nodes.get_mut(&dep).unwrap().remove_dependent(&name);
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
            node.service
                .dependencies()
                .to_owned()
                .iter()
                .for_each(|dep| self.nodes.get_mut(dep).unwrap().add_dependent(name.clone()));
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
                            self.has_service(dep),
                            DependenciesUnfulfilledSnafu {
                                service: node.name().to_owned(),
                                dependency: dep.to_owned()
                            }
                        );
                        ensure!(
                            self.nodes.get(dep).unwrap().service.runlevel() == runlevel,
                            DependenciesMustHaveSameRunLevelSnafu {
                                service: node.name(),
                                dependency: dep
                            }
                        );
                        Ok(())
                    })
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

        self.nodes
            .get_index(node)
            .unwrap()
            .1
            .service
            .dependencies()
            .iter()
            .map(|dep| self.nodes.get_index_of(dep).unwrap())
            .try_for_each(|dep| -> Result<()> {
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
            let node_index = self
                .nodes
                .get_index_of(service)
                .context(ServiceNotEnabledSnafu { service })?;
            self.enabled_services.remove(&node_index);
            if !self.is_node_required(node_index) {
                self.remove_node(service);
            }

            Ok(())
        })
    }

    // Removal is name-based: removing a node swaps another node into its
    // index, so any index held across a (possibly recursive) removal would
    // be stale.
    fn remove_node(
        &mut self,
        name: &str,
    ) {
        let Some(index) = self.nodes.get_index_of(name) else {
            // Already removed through another dependency chain
            return;
        };

        let name = name.to_owned();
        let dependencies = self.nodes[index].service.dependencies().to_owned();
        for dep in &dependencies {
            if let Some(dep_node) = self.nodes.get_mut(dep) {
                dep_node.remove_dependent(&name);
            }
        }

        self.swap_remove_index(index);

        for dep in &dependencies {
            if let Some(dep_index) = self.nodes.get_index_of(dep) {
                if !self.is_node_required(dep_index) {
                    self.remove_node(dep);
                }
            }
        }
    }

    /// Remove the node at `index`, keeping `enabled_services` in sync with
    /// the node that gets swapped into its place.
    fn swap_remove_index(
        &mut self,
        index: usize,
    ) {
        self.nodes.swap_remove_index(index);
        self.enabled_services.remove(&index);
        // The node previously at the highest index now lives at `index`
        let last_index = self.nodes.len();
        if self.enabled_services.remove(&last_index) {
            self.enabled_services.insert(index);
        }
    }

    fn is_node_required(
        &self,
        index: usize,
    ) -> bool {
        self.enabled_services.contains(&index) || self.nodes[index].has_dependents()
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
        // bar keeps its enabled flag at its new index
        assert!(
            graph
                .enabled_services
                .contains(&graph.nodes.get_index_of("bar").unwrap())
        );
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
}
