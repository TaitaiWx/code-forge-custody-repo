mod history;
mod scan_reports;

use std::{io, num::IntErrorKind, time::Duration, vec::IntoIter};

use axum::{
    Extension, Json, Router,
    body::{Body, Bytes},
    extract::{Path, RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::get,
};
use forged_store::{
    JOB_LOG_BATCH_SIZE, PipelineLogBatch, PipelineLogLine, PipelineRun, PipelineRunJob,
};
use futures_util::stream;
use jiff::Timestamp;
use serde::Serialize;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{api_error, private_response, repository::RepositoryState};

const POLL_INTERVAL: Duration = Duration::from_secs(1);

pub(super) fn router(config: &crate::Config) -> Router<RepositoryState> {
    Router::new()
        .route("/api/pipelines", get(history::list))
        .route("/api/repos/{owner}/{name}/pipelines", get(pipelines))
        .route("/api/repos/{owner}/{name}/pipelines/{id}", get(pipeline))
        .route(
            "/api/repos/{owner}/{name}/jobs/{job_id}/logs",
            get(job_logs),
        )
        .route(
            "/api/repos/{owner}/{name}/jobs/{job_id}/logs/stream",
            get(job_log_stream),
        )
        .merge(scan_reports::router(config))
}

async fn pipelines(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    identity: super::write_auth::RequestIdentity,
) -> Result<Response, Response> {
    let (repo, actor) =
        pipeline_access(&state, identity.0.map(|(actor, _)| actor.id), &owner, &name).await?;
    let limit = query_integer(query.as_deref(), "limit");
    let rows = state
        .store
        .repository_pipelines(repo, actor, limit)
        .await
        .map_err(|error| read_error(error, "could not load pipelines"))?;
    let pipelines: Vec<_> = rows.into_iter().map(PipelineDto::from).collect();
    Ok(private_response(Json(pipelines).into_response()))
}

async fn pipeline(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    identity: super::write_auth::RequestIdentity,
) -> Result<Response, Response> {
    let (actor, _) = identity
        .0
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))?;
    crate::git_access::validate(&owner, &name)
        .map_err(|err| super::repository::access_error(err, false))?;
    let id = positive_id(&id, "invalid pipeline id")?;
    let key = forged_store::RepositoryKey::Path(&owner, &name);
    let Some((pipeline, jobs)) = state
        .store
        .repository_pipeline_detail(key, actor.id, id)
        .await
        .map_err(|error| read_error(error, "could not load pipeline"))?
    else {
        state.lookup(&owner, &name, Some(actor.id), false).await?;
        return Err(api_error(StatusCode::NOT_FOUND, "pipeline not found"));
    };
    Ok(private_response(
        Json(PipelineDetail {
            pipeline: pipeline.into(),
            jobs: jobs.into_iter().map(JobDto::from).collect(),
        })
        .into_response(),
    ))
}

async fn job_logs(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    RawQuery(query): RawQuery,
    shutdown: Option<Extension<CancellationToken>>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let shutdown = shutdown.map(|Extension(token)| token).unwrap_or_default();
    let (mut access, high_water) = tokio::select! {
        biased;
        _ = shutdown.cancelled() => return Err(shutting_down()),
        result = open_job(state, headers, owner, name, &id) => result?,
    };
    let from = query_integer(query.as_deref(), "from");
    let mut params = url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes());
    if let Some((_, term)) = params.clone().find(|(key, _)| key == "q") {
        return tokio::select! {
            _ = shutdown.cancelled() => Err(shutting_down()),
            result = access.search(&term, from.max(0), high_water.unwrap_or(-1)) => result,
        };
    }
    let plain = params.any(|(key, value)| key == "format" && value == "text");
    let Some(through) = high_water.filter(|last| *last >= from) else {
        if plain {
            return Ok(private_response("".into_response()));
        }
        return Ok(private_response(Json(Vec::<LogDto>::new()).into_response()));
    };
    let batch = tokio::select! {
        biased;
        _ = shutdown.cancelled() => return Err(shutting_down()),
        result = access.read_batch(from, through) =>
            result.map_err(|error| read_error(error, "could not load job logs"))?,
    };
    let next = history_cursor(&batch.lines, through);
    let logs = RestLogs {
        access,
        through,
        lines: batch.lines.into_iter(),
        next,
        plain,
        opened: plain,
        wrote_line: false,
        closed: false,
    };
    let body = Body::from_stream(stream::try_unfold(logs, move |logs| {
        let shutdown = shutdown.clone();
        async move {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => Err(io::Error::from(io::ErrorKind::Interrupted)),
                result = logs.next_chunk() => result,
            }
        }
    }));
    Ok(private_response(
        (
            [(
                header::CONTENT_TYPE,
                if plain {
                    "text/plain; charset=utf-8"
                } else {
                    "application/json"
                },
            )],
            body,
        )
            .into_response(),
    ))
}

async fn job_log_stream(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    shutdown: Option<Extension<CancellationToken>>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let shutdown = shutdown.map(|Extension(token)| token).unwrap_or_default();
    let from = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|id| *id >= 0)
        .and_then(|id| id.checked_add(1))
        .unwrap_or_default();
    let initial = async {
        let (mut access, _) = open_job(state, headers, owner, name, &id).await?;
        let batch = access
            .read_batch(from, i64::MAX)
            .await
            .map_err(|error| read_error(error, "could not load job logs"))?;
        Ok::<_, Response>((access, batch))
    };
    let (access, batch) = tokio::select! {
        biased;
        _ = shutdown.cancelled() => return Err(shutting_down()),
        result = initial => result?,
    };
    let mut logs = LiveLogs {
        access,
        lines: Vec::new().into_iter(),
        next: Some(from),
        poll_at: Instant::now(),
        terminal_seen: false,
        send_end: false,
        closed: false,
    };
    logs.install(batch);
    let events = stream::try_unfold(logs, move |logs| {
        let shutdown = shutdown.clone();
        async move {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => Ok(None),
                result = logs.next_event() => result,
            }
        }
    });
    let mut response = Sse::new(events)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("ping"),
        )
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(private_response(response))
}

async fn repository_access(
    state: &RepositoryState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<(i64, i64), Response> {
    let identity = state
        .authentication
        .identify(headers, false)
        .await
        .map_err(IntoResponse::into_response)?;
    pipeline_access(state, identity.map(|actor| actor.id), owner, name).await
}

async fn pipeline_access(
    state: &RepositoryState,
    actor: Option<i64>,
    owner: &str,
    name: &str,
) -> Result<(i64, i64), Response> {
    let id = actor.ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))?;
    let repository = state.lookup(owner, name, Some(id), false).await?;
    Ok((repository.id, id))
}

async fn open_job(
    state: RepositoryState,
    headers: HeaderMap,
    owner: String,
    name: String,
    id: &str,
) -> Result<(JobLogAccess, Option<i64>), Response> {
    let (repo_id, actor_id) = repository_access(&state, &headers, &owner, &name).await?;
    let job_id = positive_id(id, "invalid job id")?;
    let last = state
        .store
        .repository_job_log_high_water(repo_id, actor_id, job_id)
        .await
        .map_err(|error| read_error(error, "could not load job"))?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "job not found"))?;
    Ok((
        JobLogAccess {
            state,
            headers,
            owner,
            name,
            repo_id,
            actor_id,
            job_id,
            checked_at: Instant::now(),
        },
        last,
    ))
}

struct JobLogAccess {
    state: RepositoryState,
    headers: HeaderMap,
    owner: String,
    name: String,
    repo_id: i64,
    actor_id: i64,
    job_id: i64,
    checked_at: Instant,
}

impl JobLogAccess {
    async fn revalidate(&mut self) -> io::Result<()> {
        let access = repository_access(&self.state, &self.headers, &self.owner, &self.name).await;
        if !matches!(access, Ok((repo, actor)) if repo == self.repo_id && actor == self.actor_id) {
            return Err(access_lost());
        }
        self.checked_at = Instant::now();
        Ok(())
    }

    // A slow client may spend longer than a polling interval draining the
    // previously authorized batch. Recheck before sending more of it.
    async fn revalidate_if_due(&mut self) -> io::Result<()> {
        if self.checked_at.elapsed() >= POLL_INTERVAL {
            self.revalidate().await?;
        }
        Ok(())
    }

    async fn read_batch(&mut self, from: i64, through: i64) -> io::Result<PipelineLogBatch> {
        self.revalidate().await?;
        self.state
            .store
            .repository_job_log_batch(self.repo_id, self.actor_id, self.job_id, from, through)
            .await
            .map_err(|error| {
                eprintln!("could not read CI log batch: {error:#}");
                io::Error::other("could not load job logs")
            })?
            .ok_or_else(access_lost)
    }
}

fn visible_text(line: &str) -> std::borrow::Cow<'_, str> {
    static CONTROL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?:\x1b\[|\x{9b})[0-?]*[ -/]*(?:[@-~]|$)|",
            r"(?:\x1b\]|\x{9d})[^\x07\x1b\x{9c}]*(?:\x07|\x1b\\|\x{9c})?|",
            r"(?:\x1b[P^_X]|[\x{90}\x{98}\x{9e}\x{9f}])[^\x1b\x{9c}]*(?:\x1b\\|\x{9c})?|",
            r"\x1b[ -/]*[0-~]|[\x00-\x08\x0b-\x1f\x7f-\x{9f}]"
        ))
        .unwrap()
    });
    CONTROL.replace_all(line, "")
}

impl JobLogAccess {
    async fn search(&mut self, term: &str, from: i64, through: i64) -> Result<Response, Response> {
        if term.is_empty() || term.len() > 512 {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "expected 1 to 512 search bytes",
            ));
        }
        let pattern = regex::RegexBuilder::new(&regex::escape(term))
            .case_insensitive(true)
            .build()
            .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid search"))?;
        let mut lines = Vec::new();
        let mut next = (from <= through).then_some(from);
        let mut scanned = 0;
        'pages: while let Some(cursor) = next {
            let batch = self
                .read_batch(cursor, through)
                .await
                .map_err(|error| read_error(error, "could not search job logs"))?;
            next = history_cursor(&batch.lines, through);
            for mut line in batch.lines {
                scanned += line.line.len() + 64;
                let text = visible_text(&line.line);
                let seq = line.seq;
                if pattern.is_match(&text) {
                    if let std::borrow::Cow::Owned(clean) = text {
                        line.line = clean;
                    }
                    lines.push(LogDto::from(line));
                }
                if lines.len() == 64 || scanned >= 8 * 1024 * 1024 {
                    next = seq.checked_add(1).filter(|n| *n <= through);
                    break 'pages;
                }
            }
        }
        #[derive(Serialize)]
        struct Matches {
            lines: Vec<LogDto>,
            next: Option<i64>,
        }
        Ok(private_response(
            Json(Matches { lines, next }).into_response(),
        ))
    }
}

struct RestLogs {
    plain: bool,
    access: JobLogAccess,
    through: i64,
    lines: IntoIter<PipelineLogLine>,
    next: Option<i64>,
    opened: bool,
    wrote_line: bool,
    closed: bool,
}

impl RestLogs {
    async fn next_chunk(mut self) -> io::Result<Option<(Bytes, Self)>> {
        if !self.opened {
            self.opened = true;
            return Ok(Some((Bytes::from_static(b"["), self)));
        }
        loop {
            if let Some(line) = self.lines.next() {
                self.access.revalidate_if_due().await?;
                if self.plain {
                    let mut text = visible_text(&line.line).into_owned();
                    text.push('\n');
                    return Ok(Some((Bytes::from(text), self)));
                }
                let mut bytes = Vec::new();
                if self.wrote_line {
                    bytes.push(b',');
                }
                self.wrote_line = true;
                serde_json::to_writer(&mut bytes, &LogDto::from(line))?;
                return Ok(Some((Bytes::from(bytes), self)));
            }
            let Some(from) = self.next else { break };
            let next = self.access.read_batch(from, self.through).await?;
            self.next = history_cursor(&next.lines, self.through);
            self.lines = next.lines.into_iter();
        }
        if self.closed || self.plain {
            return Ok(None);
        }
        self.closed = true;
        Ok(Some((Bytes::from_static(b"]\n"), self)))
    }
}

fn history_cursor(lines: &[PipelineLogLine], through: i64) -> Option<i64> {
    if lines.len() < JOB_LOG_BATCH_SIZE {
        return None;
    }
    lines
        .last()?
        .seq
        .checked_add(1)
        .filter(|next| *next <= through)
}

struct LiveLogs {
    access: JobLogAccess,
    lines: IntoIter<PipelineLogLine>,
    next: Option<i64>,
    poll_at: Instant,
    terminal_seen: bool,
    send_end: bool,
    closed: bool,
}

impl LiveLogs {
    fn install(&mut self, mut batch: PipelineLogBatch) {
        // Stop advancing if a stored log sequence reaches i64::MAX.
        if self.next.is_none() {
            batch.lines.clear();
        }
        if let Some(last) = batch.lines.last() {
            self.next = last.seq.checked_add(1);
        }
        let now = Instant::now();
        if batch.lines.len() == JOB_LOG_BATCH_SIZE {
            self.poll_at = now;
        } else {
            self.send_end = self.terminal_seen && batch.terminal;
            self.terminal_seen = batch.terminal;
            // Allow one final polling interval to read logs appended after
            // the terminal job update.
            self.poll_at = now + POLL_INTERVAL;
        }
        self.lines = batch.lines.into_iter();
    }

    async fn next_event(mut self) -> io::Result<Option<(Event, Self)>> {
        loop {
            if let Some(line) = self.lines.next() {
                self.access.revalidate_if_due().await?;
                let id = line.seq.to_string();
                let data = serde_json::to_string(&LogDto::from(line))?;
                return Ok(Some((Event::default().id(id).data(data), self)));
            }
            if self.closed {
                return Ok(None);
            }
            if self.send_end {
                self.access.revalidate_if_due().await?;
                self.closed = true;
                return Ok(Some((Event::default().event("end").data("{}"), self)));
            }
            tokio::time::sleep_until(self.poll_at).await;
            let batch = self
                .access
                .read_batch(self.next.unwrap_or(i64::MAX), i64::MAX)
                .await?;
            self.install(batch);
        }
    }
}

fn positive_id(value: &str, message: &'static str) -> Result<i64, Response> {
    value
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, message))
}

fn query_integer(query: Option<&str>, param: &str) -> i64 {
    let Some((_, value)) = url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
        .find(|(name, _)| name == param)
    else {
        return 0;
    };
    match value.parse::<i64>() {
        Ok(value) => value,
        Err(error) => match error.kind() {
            IntErrorKind::PosOverflow => i64::MAX,
            IntErrorKind::NegOverflow => i64::MIN,
            _ => 0,
        },
    }
}

fn read_error(error: impl std::fmt::Display, message: &'static str) -> Response {
    eprintln!("{message}: {error}");
    api_error(StatusCode::INTERNAL_SERVER_ERROR, message)
}

fn access_lost() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "job log access ended")
}

fn shutting_down() -> Response {
    api_error(StatusCode::SERVICE_UNAVAILABLE, "server is shutting down")
}

#[derive(Serialize)]
struct PipelineDetail {
    pipeline: PipelineDto,
    jobs: Vec<JobDto>,
}

#[derive(Serialize)]
struct PipelineDto {
    id: i64,
    commit_sha: String,
    #[serde(rename = "ref")]
    reference: String,
    workflow: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    workflow_sha: String,
    status: String,
    trigger: String,
    created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    finished_at: Option<String>,
}

impl From<PipelineRun> for PipelineDto {
    fn from(row: PipelineRun) -> Self {
        Self {
            id: row.id,
            commit_sha: row.commit_sha,
            reference: row.reference,
            workflow: row.workflow,
            workflow_sha: row.workflow_sha,
            status: row.status,
            trigger: row.trigger,
            created_at: milliseconds(&row.created_at),
            started_at: row.started_at.as_deref().map(milliseconds),
            finished_at: row.finished_at.as_deref().map(milliseconds),
        }
    }
}

#[derive(Serialize)]
struct ExecutingRunner {
    id: i64,
    name: String,
    executor: String,
}

#[derive(Serialize)]
struct JobDto {
    id: i64,
    name: String,
    image: String,
    status: String,
    exit_code: i64,
    needs: String,
    matrix_key: String,
    dependency_ids: Vec<i64>,
    runs_on: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    runner: Option<ExecutingRunner>,
    #[serde(skip_serializing_if = "Option::is_none")]
    claimed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    finished_at: Option<String>,
}

impl From<PipelineRunJob> for JobDto {
    fn from(row: PipelineRunJob) -> Self {
        Self {
            id: row.id,
            name: row.name,
            image: row.image,
            status: row.status,
            exit_code: row.exit_code,
            needs: row.needs,
            matrix_key: row.matrix_key,
            dependency_ids: row.dependency_ids,
            runs_on: row
                .labels
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            runner: match (row.runner_id, row.runner_name, row.runner_executor) {
                (Some(id), Some(name), Some(executor)) => {
                    Some(ExecutingRunner { id, name, executor })
                }
                _ => None,
            },
            claimed_at: row.claimed_at.as_deref().map(milliseconds),
            started_at: row.started_at.as_deref().map(milliseconds),
            finished_at: row.finished_at.as_deref().map(milliseconds),
        }
    }
}

#[derive(Serialize)]
struct LogDto {
    seq: i64,
    timestamp: String,
    stream: String,
    line: String,
}

impl From<PipelineLogLine> for LogDto {
    fn from(row: PipelineLogLine) -> Self {
        let timestamp = milliseconds(&row.timestamp);
        Self {
            seq: row.seq,
            timestamp,
            stream: row.stream,
            line: row.line,
        }
    }
}

fn milliseconds(timestamp: &str) -> String {
    timestamp
        .parse::<Timestamp>()
        .map(|time| format!("{time:.3}"))
        .unwrap_or_else(|_| "0001-01-01T00:00:00.000Z".to_owned())
}

#[test]
fn lifecycle_times_preserve_subsecond_queue_delays() {
    assert_eq!(
        milliseconds("2026-12-18T08:00:00.123456789+08:00"),
        "2026-12-18T00:00:00.123Z"
    );
}
