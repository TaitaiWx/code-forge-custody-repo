mod churn;

use std::{collections::HashMap, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use forged_git::ReadRepository;
use jiff::{Span, Timestamp, civil::Date};
use serde::Serialize;
use tokio::{io::AsyncReadExt, sync::Semaphore, time::timeout};

pub(crate) use churn::risk_files;

const WEEKS: usize = 52;
const GIT_STATS_TIMEOUT: Duration = Duration::from_secs(15);
static STATS_SLOTS: Semaphore = Semaphore::const_new(4);

#[derive(Serialize)]
pub(crate) struct Week {
    week_start: Date,
    count: usize,
}

#[derive(Serialize)]
pub(crate) struct Language {
    lang: &'static str,
    bytes: u64,
    pct: u64,
}

#[derive(Default, Serialize)]
pub(crate) struct GitStats {
    total_commits: usize,
    commits_per_week: Vec<Week>,
    languages: Vec<Language>,
}

#[derive(Default, Serialize)]
pub(crate) struct LanguageTotals {
    languages: HashMap<&'static str, u64>,
    total: u64,
}

pub(crate) async fn language_totals(repo: &ReadRepository, branch: &str) -> Result<LanguageTotals> {
    let _permit = STATS_SLOTS
        .try_acquire()
        .context("repository statistics capacity in use")?;
    let Some(head) = repo.resolve_branch_commit(branch).await? else {
        return Ok(LanguageTotals::default());
    };
    let languages = language_bytes(&tree(repo, &head).await?);
    let total = languages.values().copied().fold(0u64, u64::saturating_add);
    Ok(LanguageTotals { languages, total })
}

pub(crate) async fn insights(repo: &ReadRepository, branch: &str) -> Result<GitStats> {
    let _permit = STATS_SLOTS
        .try_acquire()
        .context("repository statistics capacity in use")?;
    let Some(head) = repo.resolve_branch_commit(branch).await? else {
        return Ok(GitStats::default());
    };
    let args = [
        "log",
        "--no-patch",
        "--no-show-signature",
        "--no-notes",
        "--no-decorate",
        "--max-count=50000",
        "--format=tformat:%at",
        &head,
        "--",
    ];
    let (history, tree) = tokio::try_join!(git_output(repo, &args, 2 << 20), tree(repo, &head))?;
    let (total_commits, commits_per_week) = weeks(&history)?;
    Ok(GitStats {
        total_commits,
        commits_per_week,
        languages: languages(&tree),
    })
}

async fn tree(repo: &ReadRepository, head: &str) -> Result<HashMap<String, u64>> {
    let output = git_output(repo, &["ls-tree", "-zrl", "--full-tree", head], 24 << 20).await?;
    let mut files = HashMap::new();
    for field in output
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty())
    {
        let Some(tab) = field.iter().position(|byte| *byte == b'\t') else {
            anyhow::bail!("invalid Git tree record");
        };
        let mut metadata = std::str::from_utf8(&field[..tab])?.split_ascii_whitespace();
        let Some("100644" | "100755") = metadata.next() else {
            continue;
        };
        ensure!(
            metadata.next() == Some("blob"),
            "unexpected Git object type for a regular file"
        );
        let size = metadata.nth(1).context("missing Git tree size")?.parse()?;
        if let Ok(path) = std::str::from_utf8(&field[tab + 1..]) {
            files.insert(path.to_owned(), size);
        }
    }
    Ok(files)
}

async fn git_output(repo: &ReadRepository, args: &[&str], limit: usize) -> Result<Vec<u8>> {
    timeout(GIT_STATS_TIMEOUT, async {
        let mut child = repo.spawn_read(args)?;
        let mut data = Vec::new();
        child
            .take_stdout()
            .context("Git statistics output unavailable")?
            .take(limit as u64 + 1)
            .read_to_end(&mut data)
            .await?;
        ensure!(
            data.len() <= limit,
            "Git statistics exceed the output limit"
        );
        ensure!(child.wait().await?.success(), "Git statistics unavailable");
        Ok(data)
    })
    .await
    .context("Git statistics timed out")?
}

fn weeks(history: &[u8]) -> Result<(usize, Vec<Week>)> {
    let today = jiff::tz::Offset::UTC.to_datetime(Timestamp::now()).date();
    let monday = today - Span::new().days(today.weekday().to_monday_zero_offset());
    let start = monday - Span::new().days((WEEKS as i64 - 1) * 7);
    let mut buckets: Vec<_> = (0..WEEKS)
        .map(|week| Week {
            week_start: start + Span::new().days(week as i64 * 7),
            count: 0,
        })
        .collect();
    let mut count = 0;
    for line in std::str::from_utf8(history)?.lines() {
        let timestamp = line.parse::<i64>()?;
        let date = Timestamp::from_second(timestamp)
            .context("invalid Git author time")?
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .date();
        count += 1;
        if date >= start && date <= today {
            let week = (date.duration_since(start).as_hours() / 24) as usize / 7;
            buckets[week].count += 1;
        }
    }
    Ok((count, buckets))
}

fn language_bytes(tree: &HashMap<String, u64>) -> HashMap<&'static str, u64> {
    let mut bytes = HashMap::<&'static str, u64>::new();
    for (path, size) in tree {
        if *size != 0
            && let Some(lang) = language_for(path)
        {
            let total = bytes.entry(lang).or_default();
            *total = total.saturating_add(*size);
        }
    }
    bytes
}

fn languages(tree: &HashMap<String, u64>) -> Vec<Language> {
    let bytes = language_bytes(tree);
    let total: u128 = bytes.values().map(|bytes| u128::from(*bytes)).sum();
    let mut entries: Vec<_> = bytes
        .into_iter()
        .map(|(lang, bytes)| Language {
            lang,
            bytes,
            pct: (u128::from(bytes) * 100 / total) as u64,
        })
        .collect();
    entries.sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.lang.cmp(b.lang)));
    entries.truncate(8);
    entries
}

fn language_for(path: &str) -> Option<&'static str> {
    let path = Path::new(path);
    let extension = path
        .extension()
        .and_then(|part| part.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    Some(match extension.as_str() {
        "go" => "Go",
        "js" | "mjs" | "cjs" => "JavaScript",
        "ts" => "TypeScript",
        "tsx" => "TSX",
        "jsx" => "JSX",
        "py" => "Python",
        "rb" => "Ruby",
        "java" => "Java",
        "kt" => "Kotlin",
        "rs" => "Rust",
        "c" => "C",
        "cc" | "cpp" | "cxx" => "C++",
        "h" => "C Header",
        "hpp" | "hh" => "C++ Header",
        "cs" => "C#",
        "swift" => "Swift",
        "php" => "PHP",
        "sh" | "bash" | "zsh" => "Shell",
        "sql" => "SQL",
        "html" | "htm" => "HTML",
        "css" | "scss" => "CSS",
        "md" | "markdown" => "Markdown",
        "yml" | "yaml" => "YAML",
        "toml" => "TOML",
        "json" => "JSON",
        "xml" => "XML",
        "vue" => "Vue",
        "lua" => "Lua",
        "dart" => "Dart",
        "scala" => "Scala",
        "clj" | "cljc" => "Clojure",
        "ex" | "exs" => "Elixir",
        "erl" => "Erlang",
        "hs" => "Haskell",
        "ml" => "OCaml",
        "pl" | "pm" => "Perl",
        "r" => "R",
        "jl" => "Julia",
        "zig" => "Zig",
        _ => match path.file_name()?.to_str()?.to_ascii_lowercase().as_str() {
            "dockerfile" | "containerfile" => "Dockerfile",
            "makefile" | "gnumakefile" => "Makefile",
            _ => return None,
        },
    })
}
