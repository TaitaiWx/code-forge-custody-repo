use lru::LruCache;
use std::{
    cmp::Reverse,
    num::NonZeroUsize,
    sync::{LazyLock, Mutex},
};

use anyhow::{Context, Result, ensure};
use forged_git::ReadRepository;
use jiff::{Span, Timestamp, civil::Date, tz::Offset};
use serde::Serialize;

use super::{STATS_SLOTS, Slots, cached, git_output, records};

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
    let (_, mut weeks) = history(repo, head, Some((start, offset))).await?;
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

struct WeekIndex {
    total: usize,
    groups: [Vec<(Reverse<i64>, [u8; 32])>; WEEKS],
}
pub(super) async fn history(
    repo: &ReadRepository,
    head: &str,
    page: Option<(Date, usize)>,
) -> Result<(usize, Vec<Week>)> {
    let now = Timestamp::now();
    let today = Offset::UTC.to_datetime(now).date();
    let mut weeks = buckets(today);
    let (offset, limit) = page.map_or((0, PREVIEW), |(_, offset)| (offset, PAGE));
    let end_day = now.as_second().div_euclid(86400);
    let first_day = end_day - today.duration_since(weeks[0].week_start).as_hours() / 24;
    static CACHE: Slots<WeekIndex> =
        LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(4).unwrap())));
    let key = format!("{head}/{today}");
    let slot = cached(&CACHE, key.clone());
    let index = slot
        .get_or_try_init(|| async {
            let mut index = WeekIndex {
                total: 0,
                groups: std::array::from_fn(|_| Vec::new()),
            };
            records(
                repo,
                &[
                    "log",
                    "--no-patch",
                    "--no-show-signature",
                    "--no-notes",
                    "--no-decorate",
                    "--format=tformat:%at %H",
                    head,
                    "--",
                ],
                b'\n',
                |line| {
                    let (seconds, hash) = std::str::from_utf8(line)?
                        .split_once(' ')
                        .context("invalid history entry")?;
                    let time = seconds.parse::<i64>()?;
                    let day = time.div_euclid(86400);
                    index.total += 1;
                    if (first_day..=end_day).contains(&day) {
                        ensure!(
                            hash.len() == head.len() && matches!(hash.len(), 40 | 64),
                            "invalid commit id"
                        );
                        let mut oid = [0; 32];
                        hex::decode_to_slice(hash, &mut oid[..hash.len() / 2])?;
                        index.groups[((day - first_day) / 7) as usize].push((Reverse(time), oid));
                    }
                    Ok(())
                },
            )
            .await?;
            for group in &mut index.groups {
                group.sort_unstable();
            }
            Ok::<_, anyhow::Error>(index)
        })
        .await?;
    if index.groups.iter().map(Vec::capacity).sum::<usize>() > 131_072 {
        CACHE.lock().unwrap_or_else(|e| e.into_inner()).pop(&key);
    }
    let total = index.total;
    let mut selected = Vec::new();
    for (i, (week, group)) in weeks.iter_mut().zip(&index.groups).enumerate() {
        week.count = group.len();
        if page.is_none_or(|(date, _)| date == week.week_start) {
            let i = if page.is_some() { 0 } else { i };
            selected.extend(
                group
                    .iter()
                    .skip(offset)
                    .take(limit)
                    .map(|(Reverse(time), oid)| (i, *time, hex::encode(&oid[..head.len() / 2]))),
            );
        }
    }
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
    let (count, weeks) = history(&repo, &head, None).await?;
    assert_eq!(count, 50_001);
    let week = weeks.last().unwrap();
    assert_eq!(week.count, count);
    let page = week_commits(&repo, "main", &head, week.week_start, 50_000)
        .await?
        .unwrap();
    assert_eq!(page.recent.len(), 1);
    Ok(())
}
