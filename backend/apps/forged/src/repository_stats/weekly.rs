use lru::LruCache;
use std::{
    num::NonZeroUsize,
    sync::{LazyLock, Mutex},
};

use anyhow::{Context, Result, ensure};
use forged_git::ReadRepository;
use jiff::{Span, Timestamp, civil::Date, tz::Offset};
use serde::Serialize;

use super::{GIT_STATS_TIMEOUT, STATS_SLOTS, Slots, cached, git_output};

const WEEKS: usize = 52;
const PREVIEW: usize = 3;
const PAGE: usize = 20;

#[derive(Serialize)]
pub(crate) struct Week {
    week_start: Date,
    week_end: Date,
    count: usize,
    recent: Vec<Summary>,
}

#[derive(Serialize)]
struct Summary {
    hash: String,
    author: String,
    timestamp: Timestamp,
    subject: String,
}

pub(crate) async fn week_commits(
    repo: &ReadRepository,
    branch: &str,
    head: &str,
    start: Date,
    offset: usize,
) -> Result<Option<Week>> {
    let _permit = STATS_SLOTS
        .try_acquire()
        .context("repository statistics capacity in use")?;
    if repo.resolve_branch_commit(branch).await?.as_deref() != Some(head) {
        return Ok(None);
    }
    let (_, mut weeks) = history(repo, branch, head, Some((start, offset))).await?;
    Ok(weeks.pop())
}

fn buckets(today: Date) -> Vec<Week> {
    let monday = today - Span::new().days(today.weekday().to_monday_zero_offset());
    (0..WEEKS)
        .rev()
        .map(|index| {
            let week_start = monday - Span::new().days(index as i64 * 7);
            Week {
                week_start,
                week_end: today.min(week_start + Span::new().days(6)),
                count: 0,
                recent: Vec::new(),
            }
        })
        .collect()
}

use sqlx::{Connection, QueryBuilder, SqliteConnection, sqlite::SqliteConnectOptions};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    time::timeout,
};

struct WeekIndex {
    db: SqliteConnection,
    _file: tempfile::NamedTempFile,
}

impl WeekIndex {
    async fn open() -> Result<tokio::sync::Mutex<Self>> {
        let file = tempfile::NamedTempFile::new()?;
        let options = SqliteConnectOptions::new()
            .filename(file.path())
            .pragma("cache_size", "-1024")
            .pragma("max_page_count", "65536")
            .pragma("synchronous", "OFF");
        let mut db = SqliteConnection::connect_with(&options).await?;
        sqlx::raw_sql(
            "CREATE TABLE head (sha TEXT, total INTEGER);
            CREATE TABLE counts (week INTEGER PRIMARY KEY, n INTEGER);
            CREATE TABLE history (week INTEGER, seconds INTEGER, oid BLOB,
            PRIMARY KEY (week, seconds DESC, oid)) WITHOUT ROWID;",
        )
        .execute(&mut db)
        .await?;
        Ok(tokio::sync::Mutex::new(Self { db, _file: file }))
    }

    async fn update(
        &mut self,
        repo: &ReadRepository,
        head: &str,
        first: i64,
        last: i64,
    ) -> Result<usize> {
        let old: Option<(String, i64)> = sqlx::query_as("SELECT sha,total FROM head")
            .fetch_optional(&mut self.db)
            .await?;
        let mut total = 0;
        let mut range = head.to_owned();
        if let Some((base, count)) = old {
            if base == head {
                return Ok(count as usize);
            }
            if repo
                .read_output(&["merge-base", "--is-ancestor", &base, head])
                .await?
                .0
                .success()
            {
                total = count;
                range = format!("{base}..{head}");
            }
        }
        let mut tx = self.db.begin().await?;
        if total == 0 {
            sqlx::raw_sql("DELETE FROM history; DELETE FROM counts")
                .execute(&mut *tx)
                .await?;
        }
        let mut child = repo.spawn_read(&[
            "log",
            "--no-patch",
            "--no-show-signature",
            "--no-notes",
            "--no-decorate",
            "--format=tformat:%at %H",
            &range,
            "--",
        ])?;
        let mut lines =
            BufReader::with_capacity(64 << 10, child.take_stdout().context("missing history")?)
                .lines();
        let mut counts = [0_i64; WEEKS];
        let mut batch = Vec::with_capacity(256);
        loop {
            let line = lines.next_line().await?;
            if let Some(line) = line.as_ref() {
                let (time, hash) = line.split_once(' ').context("invalid history entry")?;
                let seconds = time.parse::<i64>()?;
                let day = seconds.div_euclid(86400);
                total += 1;
                if (first..=last).contains(&day) {
                    ensure!(
                        hash.len() == head.len() && matches!(hash.len(), 40 | 64),
                        "invalid commit id"
                    );
                    let week = (day - first) / 7;
                    counts[week as usize] += 1;
                    batch.push((week, seconds, hex::decode(hash)?));
                }
            }
            if batch.len() == 256 || (line.is_none() && !batch.is_empty()) {
                let mut q = QueryBuilder::new("INSERT INTO history ");
                q.push_values(batch.drain(..), |mut b, (week, time, hash)| {
                    b.push_bind(week).push_bind(time).push_bind(hash);
                });
                q.build().execute(&mut *tx).await?;
            }
            if line.is_none() {
                break;
            }
        }
        ensure!(child.wait().await?.success(), "Git statistics unavailable");
        for (week, n) in counts.iter().enumerate().filter(|(_, n)| **n > 0) {
            sqlx::query(
                "INSERT INTO counts VALUES (?,?) ON CONFLICT(week) DO UPDATE SET n=n+excluded.n",
            )
            .bind(week as i64)
            .bind(*n)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("DELETE FROM head").execute(&mut *tx).await?;
        sqlx::query("INSERT INTO head VALUES (?,?)")
            .bind(head)
            .bind(total)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(total as usize)
    }
}

pub(super) async fn history(
    repo: &ReadRepository,
    branch: &str,
    head: &str,
    page: Option<(Date, usize)>,
) -> Result<(usize, Vec<Week>)> {
    let now = Timestamp::now();
    let today = Offset::UTC.to_datetime(now).date();
    let mut weeks = buckets(today);
    let (offset, limit) = page.map_or((0, PREVIEW), |(_, offset)| (offset, PAGE));
    let end_day = now.as_second().div_euclid(86400);
    let first_day = end_day - today.duration_since(weeks[0].week_start).as_hours() / 24;
    static CACHE: Slots<tokio::sync::Mutex<WeekIndex>> =
        LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(4).unwrap())));
    let slot = cached(&CACHE, format!("{}/{today}/{branch}", repo.repository_id()));
    let mut index = slot.get_or_try_init(WeekIndex::open).await?.lock().await;
    let total = timeout(
        GIT_STATS_TIMEOUT,
        index.update(repo, head, first_day, end_day),
    )
    .await
    .context("Git statistics timed out")??;
    let mut selected = Vec::new();
    let counts: Vec<(i64, i64)> = sqlx::query_as("SELECT week,n FROM counts ORDER BY week")
        .fetch_all(&mut index.db)
        .await?;
    for (i, count) in counts {
        let week = &mut weeks[i as usize];
        week.count = count as usize;
        if offset < week.count && page.is_none_or(|(date, _)| date == week.week_start) {
            let rows: Vec<(i64,Vec<u8>)> = sqlx::query_as("SELECT seconds,oid FROM history WHERE week=? ORDER BY seconds DESC,oid LIMIT ? OFFSET ?")
                .bind(i).bind(limit as i64).bind(offset as i64).fetch_all(&mut index.db).await?;
            let target = if page.is_some() { 0 } else { i as usize };
            selected.extend(
                rows.into_iter()
                    .map(|(seconds, oid)| (target, seconds, hex::encode(oid))),
            );
        }
    }
    drop(index);
    if let Some((date, _)) = page {
        weeks.retain(|w| w.week_start == date);
    }
    if selected.is_empty() {
        return Ok((total, weeks));
    }
    let mut args = vec![
        "log",
        "--no-walk=unsorted",
        "--no-patch",
        "--no-show-signature",
        "--no-notes",
        "--no-decorate",
        "--encoding=UTF-8",
        "--format=tformat:%H%x00%<(64,trunc)%an%x00%<(180,trunc)%s",
    ];
    args.extend(selected.iter().map(|(_, _, hash)| hash.as_str()));
    args.push("--");
    let data = git_output(repo, &args, 2 << 20).await?;
    let text = String::from_utf8_lossy(&data);
    let mut lines = text.lines();
    for (index, seconds, hash) in selected {
        let mut fields = lines
            .next()
            .context("missing commit summary")?
            .splitn(3, '\0');
        ensure!(
            fields.next() == Some(hash.as_str()),
            "unexpected commit summary"
        );
        weeks[index].recent.push(Summary {
            hash,
            timestamp: Timestamp::from_second(seconds)?,
            author: fields.next().context("missing author")?.trim_end().into(),
            subject: fields.next().context("missing subject")?.trim_end().into(),
        });
    }
    Ok((total, weeks))
}

#[test]
fn weeks_span_calendar_years_and_end_today() {
    let today = "2026-01-01".parse().unwrap();
    let weeks = buckets(today);
    assert_eq!(weeks.len(), 52);
    assert_eq!(weeks[51].week_start.to_string(), "2025-12-29");
    assert_eq!(weeks[51].week_end, today);
    assert_eq!(weeks[50].week_end.to_string(), "2025-12-28");
}

#[tokio::test]
async fn counts_history_beyond_fifty_thousand_and_reads_the_last_page() -> Result<()> {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let root = tempfile::tempdir()?;
    let path = root.path().join("team/history.git");
    ensure!(
        Command::new("git")
            .args(["init", "--bare", "-q"])
            .arg(&path)
            .status()?
            .success()
    );
    let mut import = Command::new("git")
        .current_dir(&path)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()?;
    let now = Timestamp::now().as_second();
    {
        let mut input = std::io::BufWriter::new(import.stdin.take().unwrap());
        for i in 0..50_001 {
            writeln!(
                input,
                "commit refs/heads/main\ncommitter Test <git@example.org> {now} +0000\ndata 5\n{i:05}\n"
            )?;
        }
        input.flush()?;
    }
    ensure!(import.wait()?.success());
    let lock =
        forged_git::lock_repository_for_read(root.path(), 1, super::GIT_STATS_TIMEOUT).await?;
    let repo = lock
        .open("team", "history")
        .await?
        .context("missing repository")?;
    let head = repo.resolve_branch_commit("main").await?.unwrap();
    let (count, weeks) = history(&repo, "main", &head, None).await?;
    assert_eq!(count, 50_001);
    let week = weeks.last().unwrap();
    assert_eq!(week.count, count);
    let page = week_commits(&repo, "main", &head, week.week_start, 50_000)
        .await?
        .unwrap();
    assert_eq!(page.recent.len(), 1);
    let parent =
        String::from_utf8(git_output(&repo, &["rev-parse", &format!("{head}^")], 128).await?)?;
    let (rewound, _) = history(&repo, "main", parent.trim(), None).await?;
    assert_eq!(rewound, 50_000);
    let (advanced, restored) = history(&repo, "main", &head, None).await?;
    assert_eq!(advanced, count);
    assert_eq!(restored.last().unwrap().count, count);
    Ok(())
}
