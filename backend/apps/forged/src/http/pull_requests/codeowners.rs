use std::{collections::BTreeSet, time::Duration};

use anyhow::{Context, Result, ensure};
use axum::response::Response;
use forged_git::ReadRepository;
use forged_store::{
    CodeownerAssignment, CodeownerRequirements, branch_pattern_matches, valid_branch_pattern,
};

use super::{git::git_output, merge_blocked};

const CODEOWNER_PATHS: [&str; 3] = [".forge/CODEOWNERS", ".github/CODEOWNERS", "CODEOWNERS"];
const MAX_CODEOWNER_BYTES: u64 = 256 * 1024;
const MAX_RULES: usize = 4096;
const MAX_CHANGED_FILES: usize = 20_000;
const MAX_MATCH_ATTEMPTS: usize = 8_000_000;
const MAX_CHANGED_PATH_BYTES: u64 = 8 * 1024 * 1024;

pub(super) async fn automatic_reviewers(
    git: &ReadRepository,
    base: &str,
    head: &str,
) -> Vec<String> {
    match tokio::time::timeout(Duration::from_secs(10), review_principals(git, base, head)).await {
        Ok(Ok(owners)) => owners,
        Ok(Err(error)) => {
            eprintln!("could not determine automatic CODEOWNERS reviewers: {error:#}");
            Vec::new()
        }
        Err(_) => {
            eprintln!("automatic CODEOWNERS reviewer lookup timed out");
            Vec::new()
        }
    }
}

async fn review_principals(git: &ReadRepository, base: &str, head: &str) -> Result<Vec<String>> {
    static OWNERS: crate::object_cache::Slots<Option<String>, 32> =
        crate::object_cache::Slots::new();
    let slot = OWNERS.get(format!("{}/{base}", git.repository_id()));
    let Some(source) = slot.get_or_try_init(|| load_source(git, base)).await? else {
        return Ok(Vec::new());
    };
    let rules = rules_from_text(source)?;
    let (status, output) = git_output(git, &["merge-base", base, head], 65).await?;
    let paths = match status.code() {
        Some(0) => {
            let merge_base = std::str::from_utf8(&output)?.trim_end_matches('\n');
            ensure!(
                merge_base.len() == head.len()
                    && merge_base.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "invalid PR merge base"
            );
            changed_paths(git, merge_base, head).await?
        }
        Some(1) if output.is_empty() => {
            let (status, output) = git_output(
                git,
                &["ls-tree", "-r", "-z", "--name-only", "--full-tree", head],
                MAX_CHANGED_PATH_BYTES,
            )
            .await?;
            ensure!(
                status.success(),
                "could not read paths in the PR source tree"
            );
            decode_changed_paths(&output)?
        }
        _ => anyhow::bail!("could not determine the PR merge base"),
    };
    tokio::task::spawn_blocking(move || {
        let (matched, _) = match_paths(rules, paths)?;
        let owners: BTreeSet<_> = matched
            .into_iter()
            .flat_map(|rule| rule.groups)
            .flat_map(|group| group.owners)
            .collect();
        Ok(owners.into_iter().collect())
    })
    .await
    .context("join automatic CODEOWNERS matcher")?
}

struct Rule {
    pattern: String,
    groups: Vec<CodeownerAssignment>,
}

pub(super) fn unavailable_for_merge(error: anyhow::Error) -> Response {
    eprintln!("could not verify CODEOWNERS: {error:#}");
    merge_blocked("could not evaluate CODEOWNERS in the merge result")
}

pub(super) async fn requirements_for_result(
    git: &ReadRepository,
    base: &str,
    proposed: &str,
) -> std::result::Result<CodeownerRequirements, Response> {
    let denied = unavailable_for_merge;
    let rules = load_rules(git, base).await.map_err(denied)?;
    let mut admin_required = rules.is_none();
    let rules = rules.unwrap_or_default();
    let paths = changed_paths(git, base, proposed).await.map_err(denied)?;
    let changes_policy = paths.iter().any(|path| changes_codeowners(path));
    if (admin_required || changes_policy)
        && load_rules(git, proposed).await.map_err(denied)?.is_none()
    {
        return Err(merge_blocked(
            "the merge result must contain a valid CODEOWNERS file",
        ));
    }
    let (owned_rules, unowned_policy) =
        tokio::task::spawn_blocking(move || match_paths(rules, paths))
            .await
            .context("join code ownership matcher")
            .map_err(denied)?
            .map_err(denied)?;
    admin_required |= unowned_policy;
    Ok(CodeownerRequirements {
        administrator: admin_required,
        assignments: owned_rules
            .into_iter()
            .flat_map(|rule| rule.groups)
            .collect(),
    })
}

async fn load_rules(git: &ReadRepository, tree: &str) -> Result<Option<Vec<Rule>>> {
    load_source(git, tree)
        .await?
        .as_deref()
        .map(rules_from_text)
        .transpose()
}

async fn load_source(git: &ReadRepository, tree: &str) -> Result<Option<String>> {
    let mut args = vec![
        "--literal-pathspecs",
        "ls-tree",
        "-zl",
        "--full-tree",
        tree,
        "--",
    ];
    args.extend(CODEOWNER_PATHS);
    let (status, listing) = git_output(git, &args, 4096).await?;
    ensure!(
        status.success(),
        "could not locate CODEOWNERS on the pinned revision"
    );
    let entries = std::str::from_utf8(&listing)?;
    // Git sorts tree entries by name. Resolve precedence in policy order.
    for path in CODEOWNER_PATHS {
        let Some((metadata, name)) = entries
            .split_terminator('\0')
            .filter_map(|entry| entry.split_once('\t'))
            .find(|(_, name)| *name == path)
        else {
            continue;
        };
        let fields = metadata.split_ascii_whitespace().collect::<Vec<_>>();
        let [mode, "blob", oid, bytes] = fields.as_slice() else {
            anyhow::bail!("CODEOWNERS is not a regular file");
        };
        ensure!(
            matches!(*mode, "100644" | "100755") && name == path,
            "invalid CODEOWNERS entry"
        );
        ensure!(
            oid.len() == tree.len() && oid.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid CODEOWNERS object ID"
        );
        let bytes = bytes.parse::<u64>()?;
        ensure!(bytes <= MAX_CODEOWNER_BYTES, "CODEOWNERS exceeds 256 KiB");
        let (status, body) = git_output(git, &["cat-file", "blob", oid], bytes).await?;
        ensure!(
            status.success() && body.len() as u64 == bytes,
            "could not read the CODEOWNERS blob"
        );
        return Ok(Some(String::from_utf8(body)?));
    }
    Ok(None)
}

fn rules_from_text(text: &str) -> Result<Vec<Rule>> {
    let mut rules = Vec::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let mut parts = line.split_whitespace();
        let Some(pattern) = parts.next() else {
            continue;
        };
        if parts.clone().next().is_none() {
            continue;
        }
        let fields: Vec<_> = parts.take_while(|field| !field.starts_with('#')).collect();
        let mut groups = Vec::new();
        for fields in fields.split(|part| *part == "|") {
            let mut owners = fields.iter().copied().peekable();
            let required = match owners.peek().and_then(|value| value.strip_suffix(':')) {
                Some(value) => {
                    let count = value
                        .parse::<usize>()
                        .context("invalid CODEOWNERS approval count")?;
                    ensure!(
                        (1..=100).contains(&count),
                        "CODEOWNERS approval count must be 1 to 100"
                    );
                    owners.next();
                    count
                }
                None => 1,
            };
            let owners = owners
                .map(|owner| normalize_owner(owner.strip_prefix('@').unwrap_or(owner)))
                .collect::<Vec<_>>();
            ensure!(
                !owners.is_empty()
                    && owners
                        .iter()
                        .all(|owner| !owner.is_empty() && !owner.contains([':', '|'])),
                "invalid CODEOWNERS owners"
            );
            groups.push(CodeownerAssignment {
                pattern: pattern.to_owned(),
                required,
                owners,
            });
            ensure!(groups.len() <= 32, "too many CODEOWNERS approval groups");
        }
        let inner = pattern.trim_matches('/');
        ensure!(
            !pattern.starts_with('!')
                && !inner.is_empty()
                && inner
                    .split('/')
                    .all(|component| !matches!(component, "" | "..")
                        && valid_branch_pattern(component)),
            "invalid CODEOWNERS rule"
        );
        rules.push(Rule {
            pattern: pattern.into(),
            groups,
        });
        ensure!(rules.len() <= MAX_RULES, "too many CODEOWNERS rules");
    }
    Ok(rules)
}

fn normalize_owner(owner: &str) -> String {
    if owner.contains('/') {
        owner.trim_matches('/').to_owned()
    } else {
        owner.to_ascii_lowercase()
    }
}

async fn changed_paths(git: &ReadRepository, base: &str, merged_tree: &str) -> Result<Vec<String>> {
    let (status, data) = git_output(
        git,
        &[
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "--no-renames",
            "-r",
            "-z",
            base,
            merged_tree,
            "--",
        ],
        MAX_CHANGED_PATH_BYTES,
    )
    .await?;
    ensure!(
        status.success(),
        "could not read the paths changed by the merge"
    );
    decode_changed_paths(&data)
}

fn decode_changed_paths(data: &[u8]) -> Result<Vec<String>> {
    let paths: Vec<String> = std::str::from_utf8(data)?
        .split_terminator('\0')
        .map(str::to_owned)
        .collect();
    ensure!(
        paths.len() <= MAX_CHANGED_FILES,
        "too many changed files to evaluate code ownership"
    );
    Ok(paths)
}

fn changes_codeowners(path: &str) -> bool {
    CODEOWNER_PATHS.iter().any(|policy| {
        path == *policy
            || path
                .strip_prefix(*policy)
                .is_some_and(|suffix| suffix.starts_with('/'))
    })
}

fn match_paths(rules: Vec<Rule>, paths: Vec<String>) -> Result<(Vec<Rule>, bool)> {
    let mut remaining = MAX_MATCH_ATTEMPTS;
    let mut owned = BTreeSet::new();
    let mut unowned_policy = false;
    for path in &paths {
        let mut matching = None;
        for (index, rule) in rules.iter().enumerate().rev() {
            remaining = remaining
                .checked_sub(1)
                .context("CODEOWNERS evaluation limit exceeded")?;
            if path_matches(&rule.pattern, path) {
                matching = Some(index);
                break;
            }
        }
        if let Some(index) = matching {
            owned.insert(index);
        } else if changes_codeowners(path) {
            unowned_policy = true;
        }
    }
    let owned_rules = rules
        .into_iter()
        .enumerate()
        .filter_map(|(index, rule)| owned.contains(&index).then_some(rule))
        .collect();
    Ok((owned_rules, unowned_policy))
}

fn path_matches(pattern: &str, path: &str) -> bool {
    let anchored = pattern.starts_with('/');
    let mut pattern = pattern.strip_prefix('/').unwrap_or(pattern);
    let extended;
    if let Some(directory) = pattern.strip_suffix('/') {
        if !directory.contains(['*', '?', '[']) {
            return path
                .strip_prefix(directory)
                .is_some_and(|suffix| suffix.starts_with('/'));
        }
        extended = format!("{directory}/**");
        pattern = &extended;
    }
    if !anchored && !pattern.contains('/') {
        return branch_pattern_matches(pattern, path.rsplit('/').next().unwrap_or(path));
    }
    if !pattern.contains("**") {
        return branch_pattern_matches(pattern, path);
    }
    let segments = path.split('/').collect::<Vec<_>>();
    let mut matched = vec![false; segments.len() + 1];
    matched[0] = true;
    for component in pattern.split('/') {
        if component == "**" {
            for index in 1..matched.len() {
                matched[index] |= matched[index - 1];
            }
        } else {
            for index in (1..matched.len()).rev() {
                matched[index] =
                    matched[index - 1] && branch_pattern_matches(component, segments[index - 1]);
            }
            matched[0] = false;
        }
    }
    matched[segments.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_matching_path_preserves_each_group_threshold() {
        let rules = rules_from_text(
            "* @admin\nbackend/ 2: @acme/dev @Alice | 1: @acme/security # critical",
        )
        .unwrap();
        let (matched, _) = match_paths(rules, vec!["backend/lib.rs".into()]).unwrap();
        assert_eq!(matched.len(), 1);
        let groups = &matched[0].groups;
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].required, 2);
        assert_eq!(groups[0].owners, ["acme/dev", "alice"]);
        assert_eq!(groups[1].required, 1);
    }

    #[test]
    fn rejects_missing_or_invalid_approval_thresholds() {
        for line in [
            "src/ 0: @team/dev",
            "src/ 101: @team/dev",
            "src/ 2: @team/dev |",
            "src/ 2: # no reviewers",
        ] {
            assert!(rules_from_text(line).is_err(), "{line}");
        }
    }
}
