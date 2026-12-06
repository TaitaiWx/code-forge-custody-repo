use std::{collections::BTreeMap, sync::Arc};

use serde::{Deserialize, Serialize};

use super::{Report, normalized_findings, repo_relative};

#[derive(Default, Deserialize)]
#[serde(default)]
struct ScannerOutput {
    results: Vec<Scan>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Scan {
    source: Source,
    packages: Vec<PackageScan>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Source {
    path: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PackageScan {
    package: Package,
    vulnerabilities: Vec<Advisory>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Advisory {
    id: String,
}

#[derive(Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(default)]
struct Package {
    ecosystem: String,
    name: String,
    version: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    commit: String,
}

#[derive(Default)]
struct PackageInventory {
    source: Option<Arc<str>>,
    advisories: BTreeMap<String, Option<Arc<str>>>,
}

#[derive(Serialize)]
struct Inventory<'a> {
    #[serde(flatten)]
    package: &'a Package,
    #[serde(skip_serializing_if = "str::is_empty")]
    source: &'a str,
}

#[derive(Serialize)]
struct Finding<'a> {
    id: &'a str,
    ecosystem: &'a str,
    package: &'a str,
    version: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    source: &'a str,
}

pub(super) fn parse(data: &[u8]) -> Option<Report> {
    let input: ScannerOutput = serde_json::from_slice(data).ok()?;
    let mut packages: BTreeMap<Package, PackageInventory> = BTreeMap::new();
    for scanned in input.results {
        let source = repo_relative(&scanned.source.path)
            .filter(|path| valid_text(path, 320))
            .map(Arc::from);
        for row in scanned.packages {
            let inventory = packages.entry(normalize(row.package)?).or_default();
            update_source(&mut inventory.source, &source);
            for advisory in row.vulnerabilities {
                if !valid_id(&advisory.id) {
                    return None;
                }
                update_source(
                    inventory.advisories.entry(advisory.id).or_default(),
                    &source,
                );
            }
        }
    }
    if packages.is_empty() {
        return None;
    }
    let inventory: Vec<_> = packages
        .iter()
        .map(|(package, inventory)| Inventory {
            package,
            source: inventory.source.as_deref().unwrap_or_default(),
        })
        .collect();
    let mut findings = Vec::new();
    for (package, inventory) in &packages {
        for (id, source) in &inventory.advisories {
            findings.push(Finding {
                id,
                ecosystem: &package.ecosystem,
                package: &package.name,
                version: &package.version,
                source: source.as_deref().unwrap_or_default(),
            });
        }
    }
    findings.sort_by(|a, b| {
        (a.ecosystem, a.package, a.version, a.id).cmp(&(b.ecosystem, b.package, b.version, b.id))
    });
    let (finding_count, findings) = normalized_findings(&findings)?;
    Some(Report::Dependency {
        package_count: packages.len() as i64,
        finding_count,
        findings,
        inventory: serde_json::to_string(&inventory).ok()?,
    })
}

fn update_source(previous: &mut Option<Arc<str>>, source: &Option<Arc<str>>) {
    if let Some(source) = source
        && previous.as_ref().is_none_or(|path| source < path)
    {
        *previous = Some(Arc::clone(source));
    }
}

fn normalize(mut package: Package) -> Option<Package> {
    let has_version = !package.version.is_empty();
    if !has_version {
        package.version.clone_from(&package.commit);
    }
    if package.ecosystem.eq_ignore_ascii_case("git")
        || (package.ecosystem.is_empty() && !package.commit.is_empty())
    {
        package.ecosystem = "Git".into();
        if package.commit.is_empty() {
            package.commit.clone_from(&package.version);
        }
    } else if has_version {
        package.commit.clear();
    }
    (valid_text(&package.name, 512)
        && valid_text(&package.version, 240)
        && valid_text(&package.ecosystem, 64))
    .then_some(package)
}

fn valid_text(text: &str, max_bytes: usize) -> bool {
    !text.is_empty()
        && text.len() <= max_bytes
        && text.trim() == text
        && !text.chars().any(char::is_control)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.bytes().enumerate().all(|(index, ch)| {
            ch.is_ascii_alphanumeric() || (index != 0 && matches!(ch, b'-' | b'_' | b'.'))
        })
}
