mod churn;
mod weekly;

use std::{
    collections::HashMap,
    num::NonZeroUsize,
    path::Path,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use forged_git::ReadRepository;

use lru::LruCache;
use serde::Serialize;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    sync::{OnceCell, Semaphore},
    time::timeout,
};

pub(crate) use churn::risk_files;
pub(crate) use weekly::{Week, week_commits};

const GIT_STATS_TIMEOUT: Duration = Duration::from_secs(15);
static STATS_SLOTS: Semaphore = Semaphore::const_new(4);

#[derive(Serialize)]
pub(crate) struct Language {
    lang: &'static str,
    bytes: u64,
    pct: f64,
}

#[derive(Default, Serialize)]
pub(crate) struct GitStats {
    head: String,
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
    let languages = language_bytes(repo, &head).await?;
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
    let ((total_commits, commits_per_week), tree) = tokio::try_join!(
        weekly::history(repo, branch, &head, None),
        language_bytes(repo, &head)
    )?;
    Ok(GitStats {
        head,
        total_commits,
        commits_per_week,
        languages: languages(tree),
    })
}

type Slots<T> = LazyLock<Mutex<LruCache<String, Arc<OnceCell<T>>>>>;

fn cached<T>(slots: &Slots<T>, key: String) -> Arc<OnceCell<T>> {
    slots
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert(key, Arc::default)
        .clone()
}

async fn records(
    repo: &ReadRepository,
    args: &[&str],
    delimiter: u8,
    mut visit: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    timeout(GIT_STATS_TIMEOUT, async {
        let mut child = repo.spawn_read(args)?;
        let mut stream =
            BufReader::with_capacity(64 << 10, child.take_stdout().context("missing Git output")?);
        let mut record = Vec::new();
        loop {
            record.clear();
            if (&mut stream)
                .take(64 << 10)
                .read_until(delimiter, &mut record)
                .await?
                == 0
            {
                break;
            }
            ensure!(
                record.pop() == Some(delimiter),
                "invalid or oversized Git record"
            );
            visit(&record)?;
        }
        ensure!(child.wait().await?.success(), "Git statistics unavailable");
        Ok(())
    })
    .await
    .context("Git statistics timed out")?
}

async fn visit_tree(
    repo: &ReadRepository,
    head: &str,
    sizes: bool,
    paths: &[&str],
    mut visit: impl FnMut(&str, u64),
) -> Result<()> {
    let mut args = vec![
        "--literal-pathspecs",
        "ls-tree",
        if sizes { "-zrl" } else { "-zr" },
        "--full-tree",
        head,
        "--",
    ];
    args.extend_from_slice(paths);
    records(repo, &args, 0, |field| {
        let tab = field
            .iter()
            .position(|b| *b == b'\t')
            .context("invalid Git tree record")?;
        let mut metadata = std::str::from_utf8(&field[..tab])?.split_ascii_whitespace();
        if let Some("100644" | "100755") = metadata.next()
            && let Ok(path) = std::str::from_utf8(&field[tab + 1..])
        {
            let size = if sizes {
                metadata.nth(2).context("missing Git tree size")?.parse()?
            } else {
                0
            };
            visit(path, size);
        }
        Ok(())
    })
    .await
}

type Totals = HashMap<&'static str, u64>;

async fn language_bytes(repo: &ReadRepository, head: &str) -> Result<Totals> {
    static CACHE: Slots<Totals> =
        LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(128).unwrap())));
    let tree = git_output(
        repo,
        &["rev-parse", "--verify", &format!("{head}^{{tree}}")],
        128,
    )
    .await?;
    let slot = cached(&CACHE, String::from_utf8(tree)?);
    let totals = slot
        .get_or_try_init(|| async {
            let mut totals = Totals::new();
            visit_tree(repo, head, true, &[], |path, size| {
                if size != 0
                    && let Some(lang) = language_for(path)
                {
                    let n = totals.entry(lang).or_default();
                    *n = n.saturating_add(size);
                }
            })
            .await?;
            Ok::<_, anyhow::Error>(totals)
        })
        .await?;
    Ok(totals.clone())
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

fn languages(bytes: Totals) -> Vec<Language> {
    let total: u128 = bytes.values().map(|bytes| u128::from(*bytes)).sum();
    let mut entries: Vec<_> = bytes
        .into_iter()
        .map(|(lang, bytes)| Language {
            lang,
            bytes,
            pct: bytes as f64 * 100.0 / total as f64,
        })
        .collect();
    entries.sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.lang.cmp(b.lang)));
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
