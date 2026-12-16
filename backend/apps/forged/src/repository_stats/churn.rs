use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, ensure};
use forged_git::ReadRepository;
use jiff::{SignedDuration, Timestamp, civil::Date};
use serde::Serialize;

use super::{STATS_SLOTS, git_output, visit_tree};

#[derive(Serialize)]
pub(crate) struct RiskFile {
    pub(crate) path: String,
    commits: usize,
    authors: usize,
    has_test_pair: bool,
    last_modified: Date,
}

#[derive(Default)]
struct Changes {
    present: bool,
    commits: usize,
    authors: HashSet<usize>,
    last_modified: Option<Timestamp>,
}

pub(crate) async fn risk_files(
    repo: &ReadRepository,
    branch: &str,
    days: i64,
) -> Result<Vec<RiskFile>> {
    let _permit = STATS_SLOTS
        .try_acquire()
        .context("repository statistics capacity in use")?;
    let Some(head) = repo.resolve_branch_commit(branch).await? else {
        return Ok(Vec::new());
    };
    let cutoff = Timestamp::now() - SignedDuration::from_hours(24 * days);
    let args = [
        "log",
        "--raw",
        "--root",
        "-z",
        "--no-merges",
        "--no-renames",
        "--no-decorate",
        "--no-notes",
        "--no-show-signature",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--encoding=UTF-8",
        "--max-count=2000",
        "--format=tformat:%x00%at%x00%ae",
        &head,
        "--",
    ];
    let history = git_output(repo, &args, 12 << 20).await?;
    let mut changes = churn(&history, cutoff)?;
    if changes.is_empty() {
        return Ok(Vec::new());
    }
    visit_tree(repo, &head, false, &[], |path, _| {
        if let Some(entry) = changes.get_mut(path) {
            entry.present = true;
        }
    })
    .await?;
    changes.retain(|_, entry| entry.present);
    let mut changes: Vec<_> = changes.into_iter().collect();
    let rank = |(a_path, a): &(&str, Changes), (b_path, b): &(&str, Changes)| {
        b.commits.cmp(&a.commits).then_with(|| a_path.cmp(b_path))
    };
    if changes.len() > 20 {
        changes.select_nth_unstable_by(20, rank);
        changes.truncate(20);
    }
    changes.sort_unstable_by(rank);
    let tests: HashSet<_> = changes
        .iter()
        .flat_map(|(path, _)| test_candidates(path))
        .collect();
    let mut tree = HashSet::new();
    if !tests.is_empty() {
        let mut paths: Vec<_> = tests.iter().map(String::as_str).collect();
        if paths.iter().map(|s| s.len() + 1).sum::<usize>() > 64 * 1024 {
            paths.clear();
        }
        visit_tree(repo, &head, false, &paths, |path, _| {
            if tests.contains(path) {
                tree.insert(path.to_owned());
            }
        })
        .await?;
    }
    Ok(changes
        .into_iter()
        .filter_map(|(path, change)| {
            Some(RiskFile {
                path: path.to_owned(),
                commits: change.commits,
                authors: change.authors.len(),
                has_test_pair: test_candidates(path)
                    .iter()
                    .any(|candidate| tree.contains(candidate)),
                last_modified: jiff::tz::Offset::UTC
                    .to_datetime(change.last_modified?)
                    .date(),
            })
        })
        .collect())
}

fn churn(history: &[u8], cutoff: Timestamp) -> Result<HashMap<&str, Changes>> {
    let mut fields = history.split(|byte| *byte == 0).peekable();
    let mut authors = HashMap::new();
    let mut by_path = HashMap::<&str, Changes>::new();
    let mut commit = None;
    while let Some(field) = fields.next() {
        // Git adds line separators around records when emitting a date and
        // name followed by the raw diff. Paths always follow their own header.
        let record = field.trim_ascii_start();
        if record.is_empty() {
            while fields
                .peek()
                .is_some_and(|field| field.trim_ascii().is_empty())
            {
                fields.next();
            }
            let Some(timestamp) = fields.next() else {
                break;
            };
            let seconds = std::str::from_utf8(timestamp)?.parse::<i64>()?;
            let time = Timestamp::from_second(seconds).context("invalid Git author time")?;
            let email = fields.next().context("missing Git author address")?;
            let next_author = authors.len();
            let author = *authors.entry(email).or_insert(next_author);
            commit = (time >= cutoff).then_some((time, author));
            continue;
        }
        ensure!(record.starts_with(b":"), "invalid Git raw history record");
        let raw_path = fields.next().context("missing Git history path")?;
        if let (Some((time, author)), Ok(path)) = (commit, std::str::from_utf8(raw_path))
            && path.len() <= 1024
            && !path.chars().any(char::is_control)
            && source_path(path)
        {
            let change = by_path.entry(path).or_default();
            change.commits += 1;
            change.authors.insert(author);
            change.last_modified = change.last_modified.max(Some(time));
        }
    }
    Ok(by_path)
}

fn source_path(path: &str) -> bool {
    let (dir, base) = path.rsplit_once('/').unwrap_or(("", path));
    let lower = base.to_ascii_lowercase();
    !dir.split('/').any(|part| {
        matches!(
            part,
            "node_modules"
                | ".git"
                | ".github"
                | "dist"
                | "build"
                | "out"
                | "target"
                | ".next"
                | ".nuxt"
                | "vendor"
                | ".venv"
                | "__pycache__"
                | "__tests__"
                | "tests"
                | "test"
        )
    }) && !matches!(
        lower.rsplit_once('.').map(|(_, ext)| ext),
        Some(
            "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "pdf"
                | "zip"
                | "tar"
                | "gz"
                | "bz2"
                | "woff"
                | "woff2"
                | "ttf"
                | "eot"
                | "otf"
                | "mp3"
                | "mp4"
                | "webm"
                | "mov"
                | "exe"
                | "dll"
                | "so"
                | "dylib"
                | "bin"
        )
    ) && !lower.contains(".test.")
        && !lower.contains(".spec.")
        && !lower.ends_with("_test.go")
        && !lower.ends_with("_test.py")
        && !(lower.ends_with(".py") && lower.starts_with("test_"))
        && !base.ends_with("Test.java")
        && !base.ends_with("Tests.java")
        && !base.ends_with("Test.kt")
        && !lower.ends_with("_spec.rb")
}

fn test_candidates(path: &str) -> Vec<String> {
    let split = path.rfind('/').map_or(0, |offset| offset + 1);
    let (dir, base) = path.split_at(split);
    let Some((stem, ext)) = base.rsplit_once('.') else {
        return Vec::new();
    };
    match ext {
        "go" => vec![format!("{dir}{stem}_test.go")],
        "py" => vec![
            format!("{dir}test_{stem}.py"),
            format!("{dir}{stem}_test.py"),
            format!("{dir}tests/test_{stem}.py"),
        ],
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => vec![
            format!("{dir}{stem}.test.{ext}"),
            format!("{dir}{stem}.spec.{ext}"),
            format!("{dir}__tests__/{stem}.test.{ext}"),
            format!("{dir}__tests__/{stem}.spec.{ext}"),
            format!("{dir}__tests__/{stem}.{ext}"),
        ],
        "java" | "kt" => vec![
            format!("{dir}{stem}Test.{ext}"),
            format!(
                "{}{stem}Test.{ext}",
                dir.replacen("src/main/", "src/test/", 1)
            ),
        ],
        "rs" => vec![
            format!("{dir}tests/{stem}.rs"),
            format!(
                "{}tests/{stem}.rs",
                dir.split_once("src/")
                    .map_or(dir, |(crate_dir, _)| crate_dir)
            ),
        ],
        "rb" => vec![format!(
            "{}{stem}_spec.rb",
            dir.replacen("lib/", "spec/", 1)
        )],
        _ => Vec::new(),
    }
}
