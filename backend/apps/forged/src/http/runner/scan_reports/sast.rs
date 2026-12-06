use std::{borrow::Cow, collections::BTreeSet};

use percent_encoding::percent_decode_str;
use serde::{Deserialize, Deserializer, Serialize, de::IgnoredAny};

use super::{Report, normalized_findings, printable, repo_relative};

#[derive(Default, Deserialize)]
#[serde(default)]
struct ScannerOutput {
    version: String,
    runs: Option<Vec<SarifRun>>,
    results: Option<Vec<SemgrepResult>>,
    errors: Option<Vec<IgnoredAny>>,
    paths: Option<SemgrepPaths>,
}

#[derive(Deserialize)]
struct SemgrepPaths {
    scanned: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SemgrepResult {
    check_id: String,
    path: String,
    start: SemgrepStart,
    extra: SemgrepExtra,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SemgrepStart {
    line: i64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SemgrepExtra {
    severity: String,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SarifRun {
    tool: Tool,
    #[serde(deserialize_with = "present")]
    external_property_file_references: bool,
    invocations: Vec<Invocation>,
    artifacts: Vec<Artifact>,
    results: Option<Vec<SarifResult>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Tool {
    driver: Driver,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Driver {
    name: String,
    rules: Vec<RuleReference>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Invocation {
    execution_successful: bool,
    tool_execution_notifications: Vec<Notification>,
    tool_configuration_notifications: Vec<Notification>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Notification {
    level: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Artifact {
    location: ArtifactLocation,
    roles: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ArtifactLocation {
    uri: String,
    index: Option<i64>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SarifResult {
    rule_id: String,
    rule_index: Option<i64>,
    rule: RuleReference,
    kind: String,
    level: String,
    baseline_state: String,
    locations: Vec<ResultLocation>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RuleReference {
    id: String,
    index: Option<i64>,
    #[serde(deserialize_with = "present")]
    tool_component: bool,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ResultLocation {
    physical_location: PhysicalLocation,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct PhysicalLocation {
    artifact_location: ArtifactLocation,
    region: Region,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Region {
    start_line: i64,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct Finding<'a> {
    #[serde(skip_serializing_if = "path_is_empty")]
    path: Cow<'a, str>,
    #[serde(skip_serializing_if = "is_zero")]
    line: i64,
    tool: &'a str,
    rule: &'a str,
    severity: &'static str,
}

pub(super) fn parse(data: &[u8]) -> Option<Report> {
    let input: ScannerOutput = serde_json::from_slice(data).ok()?;
    if input.version.is_empty() {
        return None;
    }
    if let Some(runs) = input.runs {
        return (input.version == "2.1.0" && input.paths.is_none()).then(|| parse_sarif(&runs))?;
    }
    let paths = input.paths?;
    let files: BTreeSet<_> = paths
        .scanned
        .iter()
        .filter_map(|path| repo_path(path))
        .collect();
    let results = input.results?;
    let mut findings = BTreeSet::new();
    for result in &results {
        if !safe_label(&result.check_id, 256) {
            return None;
        }
        findings.insert(finding(
            "Semgrep",
            &result.check_id,
            &result.extra.severity,
            repo_path(&result.path).map(Cow::Borrowed),
            result.start.line,
        ));
    }
    report(
        "Semgrep".into(),
        files.len(),
        input.errors?.is_empty(),
        findings,
    )
}

fn parse_sarif(runs: &[SarifRun]) -> Option<Report> {
    let mut scanner = None;
    let mut complete = !runs.is_empty();
    let mut files = BTreeSet::new();
    let mut findings = BTreeSet::new();
    let indexed_paths: Vec<Vec<_>> = runs
        .iter()
        .map(|run| {
            run.artifacts
                .iter()
                .map(|artifact| relative_uri(&artifact.location.uri))
                .collect()
        })
        .collect();
    for (run, paths) in runs.iter().zip(&indexed_paths) {
        let tool = &run.tool.driver.name;
        if !safe_label(tool, 128) {
            return None;
        }
        match &scanner {
            None => scanner = Some(tool.clone()),
            Some(existing) if existing != tool => scanner = Some("SARIF".into()),
            Some(_) => {}
        }
        let mut has_targets = false;
        for (artifact, path) in run.artifacts.iter().zip(paths) {
            if artifact.roles.iter().any(|role| role == "analysisTarget")
                && let Some(path) = path.as_deref()
            {
                files.insert(path);
                has_targets = true;
            }
        }
        complete &= has_targets
            && run.results.is_some()
            && !run.external_property_file_references
            && !run.invocations.is_empty();
        complete &= run.invocations.iter().all(|invocation| {
            invocation.execution_successful
                && invocation
                    .tool_execution_notifications
                    .iter()
                    .chain(&invocation.tool_configuration_notifications)
                    .all(|notice| notice.level != "error")
        });
        for result in run.results.iter().flatten() {
            if matches!(
                result.kind.as_str(),
                "pass" | "notApplicable" | "informational"
            ) || result.baseline_state == "absent"
            {
                continue;
            }
            let rule = resolve_rule(result, &run.tool.driver.rules);
            if !safe_label(rule, 256) {
                return None;
            }
            if result.locations.is_empty() {
                findings.insert(finding(tool, rule, &result.level, None, 0));
            }
            for location in &result.locations {
                let physical = &location.physical_location;
                let artifact = &physical.artifact_location;
                let path = if artifact.uri.is_empty() {
                    indexed(paths, artifact.index)
                        .and_then(Option::as_deref)
                        .map(Cow::Borrowed)
                } else {
                    relative_uri(&artifact.uri).map(Cow::Owned)
                };
                findings.insert(finding(
                    tool,
                    rule,
                    &result.level,
                    path,
                    physical.region.start_line,
                ));
            }
        }
    }
    report(
        scanner.unwrap_or_else(|| "SARIF".into()),
        files.len(),
        complete,
        findings,
    )
}

fn resolve_rule<'a>(result: &'a SarifResult, rules: &'a [RuleReference]) -> &'a str {
    if !result.rule_id.is_empty() {
        return &result.rule_id;
    }
    if !result.rule.id.is_empty() {
        return &result.rule.id;
    }
    let index = result
        .rule_index
        .or(result.rule.index.filter(|_| !result.rule.tool_component));
    indexed(rules, index).map_or("", |rule| &rule.id)
}

fn indexed<T>(values: &[T], index: Option<i64>) -> Option<&T> {
    values.get(usize::try_from(index?).ok()?)
}

fn report(
    scanner: String,
    files: usize,
    complete: bool,
    findings: BTreeSet<Finding<'_>>,
) -> Option<Report> {
    let findings: Vec<_> = findings.into_iter().collect();
    let (finding_count, findings) = normalized_findings(&findings)?;
    Some(Report::Sast {
        scanner,
        scanned_files: files as i64,
        complete: complete && files > 0,
        finding_count,
        findings,
    })
}

fn finding<'a>(
    tool: &'a str,
    rule: &'a str,
    severity: &str,
    path: Option<Cow<'a, str>>,
    line: i64,
) -> Finding<'a> {
    let severity = match severity.to_ascii_lowercase().as_str() {
        "error" | "critical" | "high" => "error",
        "warning" | "medium" => "warning",
        "note" | "info" | "low" => "note",
        _ => "unknown",
    };
    let line = if path.is_some() && (0..=1_000_000_000).contains(&line) {
        line
    } else {
        0
    };
    Finding {
        tool,
        rule,
        severity,
        path: path.unwrap_or_default(),
        line,
    }
}

fn path_is_empty(path: &str) -> bool {
    path.is_empty()
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

fn present<'de, D: Deserializer<'de>>(value: D) -> Result<bool, D::Error> {
    IgnoredAny::deserialize(value).map(|_| true)
}

fn safe_label(value: &str, max_bytes: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max_bytes && printable(value)
}

fn repo_path(path: &str) -> Option<&str> {
    repo_relative(path).filter(|path| path.len() <= 4096 && printable(path))
}

fn relative_uri(raw: &str) -> Option<String> {
    if raw.contains(['?', '#'])
        || raw.starts_with('/')
        || raw.split('/').next()?.contains(':')
        || raw.bytes().enumerate().any(|(index, b)| {
            b == b'%'
                && !raw
                    .as_bytes()
                    .get(index + 1..index + 3)
                    .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
        })
    {
        return None;
    }
    let path = percent_decode_str(raw).decode_utf8().ok()?;
    repo_path(&path).map(str::to_owned)
}
