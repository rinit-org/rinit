use rinit_service::types::{
    ListenSocket,
    Script,
    ScriptEnvironment,
    Service,
    ServiceOptions,
};

/// Replace every `%i` in `value` with `instance`.
fn expand(
    value: &str,
    instance: &str,
) -> String {
    value.replace("%i", instance)
}

fn expand_script(
    script: &mut Script,
    instance: &str,
) {
    script.execute = expand(&script.execute, instance);
}

fn expand_options(
    options: &mut ServiceOptions,
    instance: &str,
) {
    for list in [
        &mut options.dependencies,
        &mut options.requires,
        &mut options.requires_one,
    ] {
        for dep in list.iter_mut() {
            *dep = expand(dep, instance);
        }
    }
}

fn expand_environment(
    env: &mut ScriptEnvironment,
    instance: &str,
) {
    for (_, value) in env.contents.iter_mut() {
        *value = expand(value, instance);
    }
    for file in env.environment_files.iter_mut() {
        *file = expand(file, instance);
    }
}

fn expand_sockets(
    sockets: &mut [ListenSocket],
    instance: &str,
) {
    for socket in sockets.iter_mut() {
        socket.address = expand(&socket.address, instance);
        if let Some(name) = &socket.name {
            socket.name = Some(expand(name, instance));
        }
    }
}

/// Turn a parsed `<base>@` template service into a concrete instance:
/// `%i` is replaced with `instance` in every relevant string (the command to
/// execute, dependencies, environment, listen socket addresses), and the
/// service's name (expected to be `<base>@`, matching the template file
/// `<base>@.system`/`<base>@.user`) has `instance` appended, turning it into
/// `<base>@<instance>`.
pub fn instantiate_template(
    service: Service,
    instance: &str,
) -> Service {
    match service {
        Service::Bundle(mut bundle) => {
            bundle.name = format!("{}{}", bundle.name, instance);
            for content in bundle.options.contents.iter_mut() {
                *content = expand(content, instance);
            }
            Service::Bundle(bundle)
        }
        Service::Longrun(mut longrun) => {
            longrun.name = format!("{}{}", longrun.name, instance);
            expand_script(&mut longrun.run, instance);
            if let Some(finish) = &mut longrun.finish {
                expand_script(finish, instance);
            }
            expand_options(&mut longrun.options, instance);
            expand_environment(&mut longrun.environment, instance);
            expand_sockets(&mut longrun.sockets, instance);
            Service::Longrun(longrun)
        }
        Service::Oneshot(mut oneshot) => {
            oneshot.name = format!("{}{}", oneshot.name, instance);
            expand_script(&mut oneshot.start, instance);
            if let Some(stop) = &mut oneshot.stop {
                expand_script(stop, instance);
            }
            expand_options(&mut oneshot.options, instance);
            expand_environment(&mut oneshot.environment, instance);
            Service::Oneshot(oneshot)
        }
        Service::Virtual(mut virtual_service) => {
            virtual_service.name = format!("{}{}", virtual_service.name, instance);
            for provider in virtual_service.providers.iter_mut() {
                *provider = expand(provider, instance);
            }
            Service::Virtual(virtual_service)
        }
    }
}

#[cfg(test)]
mod test {
    use rinit_service::types::{
        Longrun,
        Script,
        ScriptEnvironment,
        ScriptPrefix,
        ServiceOptions,
    };

    use super::*;

    #[test]
    fn instantiate_longrun() {
        let mut options = ServiceOptions::new();
        options.dependencies = vec!["dep@%i".to_string()];
        let mut environment = ScriptEnvironment::new();
        environment.add("INSTANCE", "%i".to_string());
        let service = Service::Longrun(Longrun {
            name: "getty@".to_string(),
            run: Script::new(ScriptPrefix::Bash, "agetty %i".to_string()),
            finish: None,
            options,
            environment,
            sockets: Vec::new(),
        });

        let instantiated = instantiate_template(service, "tty1");

        assert_eq!(instantiated.name(), "getty@tty1");
        let Service::Longrun(longrun) = instantiated else {
            panic!("expected a Longrun");
        };
        assert_eq!(longrun.run.execute, "agetty tty1");
        assert_eq!(longrun.options.dependencies, vec!["dep@tty1".to_string()]);
        assert_eq!(
            longrun.environment.contents,
            vec![("INSTANCE".to_string(), "tty1".to_string())]
        );
    }
}
