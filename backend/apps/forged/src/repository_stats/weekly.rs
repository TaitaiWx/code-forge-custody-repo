use std::cmp::Reverse;

use anyhow::{Context, Result, ensure};
use forged_git::ReadRepository;
use jiff::{Span, Timestamp, civil::Date, tz::Offset};
use serde::Serialize;

use super::{STATS_SLOTS, git_output};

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

pub(super) async fn history(
    repo: &ReadRepository,
    head: &str,
    page: Option<(Date, usize)>,
) -> Result<(usize, Vec<Week>)> {
    let now = Timestamp::now();
    let today = Offset::UTC.to_datetime(now).date();
    let mut weeks = buckets(today);
    let (offset, limit) = if let Some((start, offset)) = page {
        weeks.retain(|w| w.week_start == start);
        if weeks.is_empty() {
            return Ok((0, weeks));
        }
        (offset, PAGE)
    } else {
        (0, PREVIEW)
    };
    let end_day = now.as_second().div_euclid(86400);
    let first_day = end_day - today.duration_since(weeks[0].week_start).as_hours() / 24;
    let log = git_output(
        repo,
        &[
            "log",
            "--no-patch",
            "--no-show-signature",
            "--no-notes",
            "--no-decorate",
            "--max-count=50000",
            "--format=tformat:%at %H",
            head,
            "--",
        ],
        4 << 20,
    )
    .await?;
    let mut grouped = vec![Vec::new(); weeks.len()];
    let mut total = 0;
    for line in std::str::from_utf8(&log)?.lines() {
        let (seconds, hash) = line.split_once(' ').context("invalid history entry")?;
        let time = seconds.parse::<i64>()?;
        let day = time.div_euclid(86400);
        total += 1;
        if (first_day..=end_day).contains(&day)
            && let Some(group) = grouped.get_mut(((day - first_day) / 7) as usize)
        {
            group.push((Reverse(time), hash));
        }
    }

    // Author dates can be out of traversal order. Fetch titles only for the visible rows.
    let mut selected = Vec::new();
    for (i, mut group) in grouped.into_iter().enumerate() {
        weeks[i].count = group.len();
        if group.len() <= offset {
            continue;
        }
        if offset > 0 {
            group.select_nth_unstable(offset);
        }
        let rows = &mut group[offset..];
        if rows.len() > limit {
            rows.select_nth_unstable(limit);
        }
        let rows = &mut rows[..limit.min(weeks[i].count - offset)];
        rows.sort_unstable();
        selected.extend(rows.iter().map(|&(Reverse(time), hash)| (i, time, hash)));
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
    args.extend(selected.iter().map(|(_, _, hash)| *hash));
    args.push("--");
    let data = git_output(repo, &args, 2 << 20).await?;
    let text = String::from_utf8_lossy(&data);
    let mut lines = text.lines();
    for (index, seconds, hash) in selected {
        let mut fields = lines
            .next()
            .context("missing commit summary")?
            .splitn(3, '\0');
        ensure!(fields.next() == Some(hash), "unexpected commit summary");
        weeks[index].recent.push(Summary {
            hash: hash.into(),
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
