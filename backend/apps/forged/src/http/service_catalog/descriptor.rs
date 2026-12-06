mod yaml;

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

pub(super) const PATH: &str = "catalog-info.yaml";
pub(super) const MAX_BYTES: usize = 32 * 1024;
const API_VERSION: &str = "backstage.io/v1alpha1";
const WORKFLOW: &str = "name: Service checks
on: [push, pull_request]
jobs:
  catalog:
    image: alpine:3.24
    steps:
      - name: Check that the catalog descriptor is present
        run: test -s catalog-info.yaml
";

static IDENTIFIER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9](?:[A-Za-z0-9._-]{0,61}[A-Za-z0-9])?$")
        .expect("valid catalog identifier pattern")
});
static ENTITY_REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[A-Za-z][A-Za-z0-9]*:)?(?:[A-Za-z0-9][A-Za-z0-9._-]{0,62}/)?[A-Za-z0-9][A-Za-z0-9._-]{0,62}$")
        .expect("valid catalog entity reference pattern")
});

#[derive(Serialize)]
pub(super) struct Component {
    name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    description: String,
    #[serde(rename = "type")]
    component_type: String,
    lifecycle: String,
    owner: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    system: String,
}

#[derive(Deserialize)]
struct Descriptor {
    #[serde(rename = "apiVersion")]
    api_version: Option<String>,
    kind: Option<String>,
    metadata: Option<Metadata>,
    spec: Option<Spec>,
}

#[derive(Default, Deserialize)]
struct Metadata {
    name: Option<String>,
    title: Option<String>,
    description: Option<String>,
}

#[derive(Default, Deserialize)]
struct Spec {
    #[serde(rename = "type")]
    component_type: Option<String>,
    lifecycle: Option<String>,
    owner: Option<String>,
    system: Option<String>,
}

pub(super) fn parse(data: &[u8]) -> Result<Component, &'static str> {
    if data.len() > MAX_BYTES {
        return Err("catalog-info.yaml exceeds 32 KiB");
    }
    let invalid = "catalog-info.yaml must contain a valid YAML component";
    let mut documents = serde_yaml::Deserializer::from_slice(data);
    let document = yaml::project(documents.next().ok_or(invalid)?).map_err(|_| invalid)?;
    if documents.next().is_some() {
        return Err("catalog-info.yaml must contain one YAML document");
    }
    let incompatible = "catalog-info.yaml requires a backstage.io/v1alpha1 Component";
    let descriptor = serde_yaml::from_value::<Option<Descriptor>>(document).map_err(|_| invalid)?;
    let descriptor = descriptor.ok_or(incompatible)?;
    if descriptor.api_version.as_deref() != Some(API_VERSION)
        || descriptor.kind.as_deref() != Some("Component")
    {
        return Err(incompatible);
    }
    let metadata = descriptor.metadata.unwrap_or_default();
    let spec = descriptor.spec.unwrap_or_default();
    let component = Component {
        name: metadata.name.unwrap_or_default(),
        title: metadata
            .title
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_owned(),
        description: metadata
            .description
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_owned(),
        component_type: spec.component_type.unwrap_or_default(),
        lifecycle: spec.lifecycle.unwrap_or_default(),
        owner: spec.owner.unwrap_or_default(),
        system: spec.system.unwrap_or_default(),
    };
    component.validate()?;
    Ok(component)
}

impl Component {
    fn validate(&self) -> Result<(), &'static str> {
        for (value, message) in [
            (&self.name, "metadata.name must be a valid catalog name"),
            (
                &self.component_type,
                "spec.type must be a valid catalog name",
            ),
            (
                &self.lifecycle,
                "spec.lifecycle must be a valid catalog name",
            ),
        ] {
            if !IDENTIFIER.is_match(value) {
                return Err(message);
            }
        }
        if !valid_entity_reference(&self.owner) {
            return Err("spec.owner must be a valid entity reference");
        }
        if !self.system.is_empty() && !valid_entity_reference(&self.system) {
            return Err("spec.system must be a valid entity reference");
        }
        if self.title.len() > 160 || self.description.len() > 2000 {
            return Err("catalog title or description is too long");
        }
        Ok(())
    }
}

fn valid_entity_reference(value: &str) -> bool {
    value.len() <= 160 && ENTITY_REFERENCE.is_match(value)
}

pub(super) struct Template {
    manifest: String,
    readme: String,
}

impl Template {
    pub(super) fn new(repo_name: &str, repo_id: i64, owner: &str) -> Result<Self, &'static str> {
        let lower_name = repo_name.to_lowercase();
        let name = lower_name.trim_matches(['.', '_', '-']);
        let fallback = format!("service-{repo_id}");
        let name = if name.is_empty() || name.len() > 63 {
            &fallback
        } else {
            name
        };
        if !IDENTIFIER.is_match(name) {
            return Err("metadata.name must be a valid catalog name");
        }
        if !valid_entity_reference(owner) {
            return Err("spec.owner must be a valid entity reference");
        }
        Ok(Self {
            manifest: format!(
                "apiVersion: {API_VERSION}\nkind: Component\nmetadata:\n  name: '{name}'\nspec:\n  type: service\n  lifecycle: experimental\n  owner: '{owner}'\n"
            ),
            readme: format!(
                "# {name}\n\nService ownership and lifecycle are recorded in `catalog-info.yaml`. Update the descriptor and workflow as the service evolves.\n"
            ),
        })
    }

    pub(super) fn files(&self) -> [(&str, &str); 3] {
        [
            (PATH, &self.manifest),
            ("README.md", &self.readme),
            (".forge/workflow.yaml", WORKFLOW),
        ]
    }
}
