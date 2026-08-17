use rinit_service::types::{
    Bundle,
    Longrun,
    Oneshot,
    ScriptEnvironment,
    Service,
    ServiceOptions,
    Virtual,
};
use snafu::{
    ensure,
    Error,
    OptionExt,
    ResultExt,
    Snafu,
};

use crate::{
    is_empty_line::is_empty_line,
    parse_section::parse_section,
    section::{
        BundleOptionsBuilder,
        ListenSocketsBuilder,
        ScriptBuilder,
        ScriptEnvironmentBuilder,
        SectionBuilder,
        SectionBuilderError,
        ServiceOptionsBuilder,
        VirtualOptionsBuilder,
    },
};

#[derive(Snafu, Debug)]
pub enum ServiceBuilderError {
    #[snafu(display("cannot find any section"))]
    EmptyService,
    #[snafu(display("error in section {}", section))]
    ErrorInSection {
        section: String,
        source: SectionBuilderError,
    },
    #[snafu(display("section header not found"))]
    SectionHeaderNotFound,
    #[snafu(display("{} is not a valid section", section))]
    InvalidSection { section: String },
}

macro_rules! parse_sections{
    ($self:ident, $( $section:expr, $builder:expr ),*) => {
    fn parse(&mut $self, lines: &[&str]) -> Result<(), ServiceBuilderError> {
        use self::InvalidSectionSnafu;
        let mut lines: &[&str] = lines;
        let mut start = 0;
        let len = lines.len();
        loop {
            if len <= start || !is_empty_line(lines[start].trim()) {
                break
            }
            start += 1;
        }
        ensure!(len > start, EmptyServiceSnafu);
        lines = &lines[start..];
        loop {
            let section = parse_section(&lines[0]).with_context(|| SectionHeaderNotFoundSnafu)?;
            lines = match section {
                $(
                    $section => {
                        $builder.parse_until_next_section(&lines[1..]).with_context(|_| ErrorInSectionSnafu { section: section.to_string() })?
                    },
                )*

                _ => { return InvalidSectionSnafu { section: section.to_string() }.fail(); }
            };

            if lines.is_empty() {
                break;
            }
        }
        Ok(())
    }
}}

pub trait ServiceBuilder {
    fn build(self) -> Result<Service, Box<dyn snafu::Error + Send + Sync>>;
    fn parse(
        &mut self,
        lines: &[&str],
    ) -> Result<(), ServiceBuilderError>;
}

pub struct BundleBuilder {
    name: String,
    options_builder: BundleOptionsBuilder,
}

#[derive(Snafu, Debug)]
pub enum BundleBuilderError {
    #[snafu(display("no options section found"))]
    NoOptionsSection,
}

impl BundleBuilder {
    pub fn new(name: String) -> Self {
        Self {
            name,
            options_builder: BundleOptionsBuilder::new(),
        }
    }
}

pub struct OneshotBuilder {
    name: String,
    start_builder: ScriptBuilder,
    stop_builder: ScriptBuilder,
    options_builder: ServiceOptionsBuilder,
    env_builder: ScriptEnvironmentBuilder,
}

#[derive(Snafu, Debug)]
pub enum OneshotBuilderError {
    #[snafu(display("no start section found"))]
    NoStartSection,
}

impl OneshotBuilder {
    pub fn new(name: String) -> Self {
        Self {
            name,
            start_builder: ScriptBuilder::new(),
            stop_builder: ScriptBuilder::new(),
            options_builder: ServiceOptionsBuilder::new(),
            env_builder: ScriptEnvironmentBuilder::new(),
        }
    }
}

pub struct LongrunBuilder {
    name: String,
    run_builder: ScriptBuilder,
    finish_builder: ScriptBuilder,
    options_builder: ServiceOptionsBuilder,
    env_builder: ScriptEnvironmentBuilder,
    sockets_builder: ListenSocketsBuilder,
}

#[derive(Snafu, Debug)]
pub enum LongrunBuilderError {
    #[snafu(display("no start section found"))]
    NoRunSection,
}

impl LongrunBuilder {
    pub fn new(name: String) -> Self {
        Self {
            name,
            run_builder: ScriptBuilder::new(),
            finish_builder: ScriptBuilder::new(),
            options_builder: ServiceOptionsBuilder::new(),
            env_builder: ScriptEnvironmentBuilder::new(),
            sockets_builder: ListenSocketsBuilder::new(),
        }
    }
}

pub struct VirtualBuilder {
    name: String,
    options_builder: VirtualOptionsBuilder,
}

#[derive(Snafu, Debug)]
pub enum VirtualBuilderError {
    #[snafu(display("no options section found"))]
    NoVirtualOptionsSection,
}

impl VirtualBuilder {
    pub fn new(name: String) -> Self {
        Self {
            name,
            options_builder: VirtualOptionsBuilder::new(),
        }
    }
}

impl ServiceBuilder for VirtualBuilder {
    fn build(self) -> Result<Service, Box<dyn Error + Send + Sync>> {
        Ok(Service::Virtual(Virtual {
            name: self.name,
            providers: self
                .options_builder
                .providers
                .with_context(|| NoVirtualOptionsSectionSnafu)??,
        }))
    }

    parse_sections!(self, "options", self.options_builder);
}

impl ServiceBuilder for BundleBuilder {
    fn build(self) -> Result<Service, Box<dyn Error + Send + Sync>> {
        Ok(Service::Bundle(Bundle {
            name: self.name,
            options: self
                .options_builder
                .bundle_options
                .with_context(|| NoOptionsSectionSnafu)??,
        }))
    }

    parse_sections!(self, "options", self.options_builder);
}

impl ServiceBuilder for OneshotBuilder {
    fn build(self) -> Result<Service, Box<dyn Error + Send + Sync>> {
        Ok(Service::Oneshot(Oneshot {
            name: self.name,
            start: self
                .start_builder
                .script
                .with_context(|| NoStartSectionSnafu)??,
            stop: if let Some(stop) = self.stop_builder.script {
                Some(stop?)
            } else {
                None
            },
            options: self
                .options_builder
                .options
                .unwrap_or_else(|| Ok(ServiceOptions::new()))?,
            environment: self
                .env_builder
                .environment
                .unwrap_or_else(|| Ok(ScriptEnvironment::new()))?,
        }))
    }

    parse_sections!(
        self,
        "start",
        self.start_builder,
        "stop",
        self.stop_builder,
        "options",
        self.options_builder,
        "env",
        self.env_builder
    );
}

impl ServiceBuilder for LongrunBuilder {
    fn build(self) -> Result<Service, Box<dyn Error + Send + Sync>> {
        Ok(Service::Longrun(Longrun {
            name: self.name,
            run: self
                .run_builder
                .script
                .with_context(|| NoRunSectionSnafu)??,
            finish: if let Some(finish) = self.finish_builder.script {
                Some(finish?)
            } else {
                None
            },
            options: self
                .options_builder
                .options
                .unwrap_or_else(|| Ok(ServiceOptions::new()))?,
            environment: self
                .env_builder
                .environment
                .unwrap_or_else(|| Ok(ScriptEnvironment::new()))?,
            sockets: self.sockets_builder.sockets.unwrap_or_default(),
        }))
    }

    parse_sections!(
        self,
        "run",
        self.run_builder,
        "finish",
        self.finish_builder,
        "options",
        self.options_builder,
        "env",
        self.env_builder,
        "sockets",
        self.sockets_builder
    );
}
