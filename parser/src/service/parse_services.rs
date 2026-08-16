use std::{
    collections::HashSet,
    path::{
        Path,
        PathBuf,
    },
};

use rinit_service::{
    dirs::Dirs,
    types::Service,
};
use snafu::{
    ensure,
    ResultExt,
    Snafu,
};

use crate::{
    instantiate_template,
    parse_service,
    ParseServiceError,
};

#[derive(Snafu, Debug)]
pub enum ServicesParserError {
    #[snafu(display("unable to parse service"))]
    ParsingServiceError { source: ParseServiceError },
    #[snafu(display("could not find service file for {:?}", service))]
    CouldNotFindService { service: String },
    #[snafu(display(
        "the service name is different than the file name for {:?}",
        service_file
    ))]
    NameNotMatchingFile { service_file: PathBuf },
}

pub fn parse_services(
    services: Vec<String>,
    dirs: &Dirs,
    system: bool,
) -> Result<Vec<Service>, ServicesParserError> {
    let service_dirs = dirs.service_directories();
    let mut services_already_parsed = services.clone().into_iter().collect::<HashSet<String>>();
    let mut results = Vec::new();
    let mut to_parse = services
        .into_iter()
        .map(|service| {
            // If we don't find the services passed as args on the system, return an error
            if let Some((file, instance)) = get_service_file(&service, &service_dirs, system) {
                Ok((service, file, instance))
            } else {
                Err(ServicesParserError::CouldNotFindService { service })
            }
        })
        .collect::<Result<Vec<(String, PathBuf, Option<String>)>, ServicesParserError>>()?;

    while let Some((name, file, instance)) = to_parse.pop() {
        let service = parse_service(&file).context(ParsingServiceSnafu {})?;
        let service = match instance {
            Some(instance) => instantiate_template(service, &instance),
            None => service,
        };
        ensure!(
            service.name() == name,
            NameNotMatchingFileSnafu { service_file: file }
        );
        // Skip services that we can't found, the dependency graph will
        // handle the error. requires-one candidates are included too: any
        // that exist on disk get parsed so the graph can pick among them,
        // and a missing one is fine since it's only ever one alternative
        // among possibly several.
        to_parse.extend(
            service
                .dependencies()
                .iter()
                .chain(service.requires_one().iter())
                .filter_map(|service| {
                    if services_already_parsed.insert(service.clone()) {
                        get_service_file(service, &service_dirs, system)
                            .map(|(file, instance)| (service.clone(), file, instance))
                    } else {
                        None
                    }
                }),
        );

        results.push(service);
    }

    Ok(results)
}

/// Look up the file backing `service`. An exact `<service>.system`/
/// `<service>.user` file always takes precedence; if none exists and
/// `service` is of the form `<base>@<instance>`, fall back to the template
/// file `<base>@.system`/`<base>@.user`, returning the instance name to
/// substitute into it.
fn get_service_file(
    service: &str,
    paths: &[PathBuf],
    system: bool,
) -> Option<(PathBuf, Option<String>)> {
    if let Some(file) = find_service_file(service, paths, system) {
        return Some((file, None));
    }

    let (base, instance) = service.split_once('@')?;
    if instance.is_empty() {
        return None;
    }
    let template = format!("{base}@");
    find_service_file(&template, paths, system).map(|file| (file, Some(instance.to_string())))
}

fn find_service_file(
    service: &str,
    paths: &[PathBuf],
    system: bool,
) -> Option<PathBuf> {
    paths.iter().find_map(|path| {
        let service_file =
            path.join(Path::new(service).with_extension(if system { "system" } else { "user" }));
        if service_file.exists() {
            Some(service_file)
        } else {
            None
        }
    })
}

#[cfg(test)]
mod test {
    use rinit_service::dirs::Dirs;

    use super::*;

    #[test]
    fn parse_template_instance() {
        let root = std::env::temp_dir().join(format!(
            "rinit-test-parse-template-{:?}",
            std::thread::current().id()
        ));
        let user_dir = root.join("user");
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::write(
            user_dir.join("getty@.user"),
            "name = getty@\ntype = oneshot\n\n[options]\ndependencies = [ base@%i ]\n\n[start]\nexecute = (\n    agetty %i\n)\nprefix = bash\n",
        )
        .unwrap();
        std::fs::write(
            user_dir.join("base@.user"),
            "name = base@\ntype = oneshot\n\n[start]\nexecute = (\n    echo base for %i\n)\nprefix = bash\n",
        )
        .unwrap();

        let dirs = Dirs {
            configdir: root.clone(),
            datadir: root.clone(),
            ..Default::default()
        };

        let services = parse_services(vec!["getty@tty1".to_string()], &dirs, false).unwrap();

        std::fs::remove_dir_all(&root).ok();

        let names: Vec<&str> = services.iter().map(|s| s.name()).collect();
        assert!(names.contains(&"getty@tty1"));
        assert!(names.contains(&"base@tty1"));

        let getty = services.iter().find(|s| s.name() == "getty@tty1").unwrap();
        assert_eq!(getty.dependencies(), vec!["base@tty1".to_string()]);
        let Service::Oneshot(getty) = getty else {
            panic!("expected a Oneshot");
        };
        assert_eq!(getty.start.execute, "    agetty tty1\n");
    }
}
