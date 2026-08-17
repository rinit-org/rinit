use std::collections::HashMap;

use snafu::{
    OptionExt,
    Snafu,
};

use super::SectionBuilder;

#[derive(Snafu, Debug)]
pub enum VirtualOptionsBuilderError {
    #[snafu(display("empty providers found"))]
    EmptyProviders,
}

pub struct VirtualOptionsBuilder {
    pub providers: Option<Result<Vec<String>, VirtualOptionsBuilderError>>,
}

type Result<T, E = VirtualOptionsBuilderError> = std::result::Result<T, E>;

impl VirtualOptionsBuilder {
    pub fn new() -> Self {
        VirtualOptionsBuilder { providers: None }
    }
}

impl SectionBuilder for VirtualOptionsBuilder {
    fn build(
        &mut self,
        _values: &mut HashMap<&'static str, String>,
        array_values: &mut HashMap<&'static str, Vec<String>>,
        _code_values: &mut HashMap<&'static str, String>,
    ) {
        self.providers = Some(
            array_values
                .remove("providers")
                .with_context(|| EmptyProvidersSnafu),
        );
    }

    fn get_fields(&self) -> &'static [&'static str] {
        &[]
    }

    fn get_array_fields(&self) -> &'static [&'static str] {
        &["providers"]
    }

    fn get_code_fields(&self) -> &'static [&'static str] {
        &[]
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::section::SectionBuilderError;

    #[test]
    fn parse_section() {
        let mut builder = VirtualOptionsBuilder::new();
        assert!(
            builder
                .parse_until_next_section(&["providers = [ cronie fcron ]"])
                .unwrap()
                .is_empty()
        );

        let providers = builder.providers.unwrap().unwrap();
        assert_eq!(providers, vec!["cronie".to_string(), "fcron".to_string()]);
    }

    #[test]
    fn parse_section_empty_providers_errors() {
        let mut builder = VirtualOptionsBuilder::new();
        assert!(
            builder
                .parse_until_next_section(&[])
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            builder.providers.unwrap(),
            Err(VirtualOptionsBuilderError::EmptyProviders)
        ));
    }

    #[test]
    fn parse_section_invalid_field() {
        let mut builder = VirtualOptionsBuilder::new();
        assert_eq!(
            builder
                .parse_until_next_section(&["foo = [ bar ]"])
                .unwrap_err(),
            SectionBuilderError::InvalidField {
                field: "foo".to_string()
            }
        );
    }
}
