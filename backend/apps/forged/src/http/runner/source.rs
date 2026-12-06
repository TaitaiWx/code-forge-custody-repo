use std::io;

use anyhow::{Context, Result, ensure};
use axum::{
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_git::{GitProcess, ReadRepository};
use forged_store::RunnerJobContext;
use futures_util::{StreamExt, stream};
use http_body::Frame;
use http_body_util::StreamBody;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{push_ci, repository_storage};

use super::{JobAccess, RunnerService, api_error, lease_lost, private_response};

const PACK_STATUS: &str = "x-forged-pack-status";
const MAX_WORKFLOW_BYTES: u64 = 1 << 20;

pub(super) async fn pack(
    State(state): State<RunnerService>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let access = state.job_access(&headers, &id).await?;
    let (job, repo) = open_repository(&state, &access).await?;
    if !valid_revision(&job.commit_sha) {
        return Err(api_error(StatusCode::CONFLICT, "job has no valid commit"));
    }
    let body = pack_body(&repo, &job.commit_sha)
        .await
        .map_err(source_unavailable)?;
    state.context(&access).await?;
    Ok(private_response(
        (
            [
                (header::CONTENT_TYPE, "application/x-git-packed-objects"),
                (header::TRAILER, PACK_STATUS),
            ],
            body,
        )
            .into_response(),
    ))
}

pub(super) async fn workflow(
    State(state): State<RunnerService>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let access = state.job_access(&headers, &id).await?;
    let (job, repo) = open_repository(&state, &access).await?;
    if job.trigger != "merge_queue" || job.workflow_sha.is_empty() {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "job uses its checkout workflow",
        ));
    }
    let body = read_workflow(&repo, &job.workflow_sha, &job.workflow)
        .await
        .map_err(source_unavailable)?;
    // Workflow generation may have taken longer than the initial lease.
    state.context(&access).await?;
    Ok(private_response(
        ([(header::CONTENT_TYPE, "application/yaml")], body).into_response(),
    ))
}

pub(super) async fn open_repository(
    state: &RunnerService,
    access: &JobAccess,
) -> Result<(RunnerJobContext, ReadRepository), Response> {
    let initial = state.context(access).await?;
    let Some((repository, git)) =
        repository_storage::open_repository(&state.store, &state.repositories, initial.repo_id)
            .await
            .map_err(source_unavailable)?
    else {
        return Err(api_error(StatusCode::NOT_FOUND, "repository not found"));
    };
    let current = state.context(access).await?;
    if current.repo_id != repository.id
        || current.pipeline_id != initial.pipeline_id
        || current.repo_owner != repository.namespace
        || current.repo_name != repository.name
    {
        return Err(lease_lost());
    }
    Ok((current, git))
}

pub(super) fn valid_revision(revision: &str) -> bool {
    push_ci::object_id(revision)
}

async fn pack_body(repo: &ReadRepository, commit: &str) -> Result<Body> {
    ensure!(
        exact_commit(repo, commit).await?,
        "the assigned commit is unavailable"
    );
    let mut process = repo.spawn_read_with_input(&["pack-objects", "--stdout", "--revs"])?;
    let mut input = process
        .take_stdin()
        .context("pack-objects stdin unavailable")?;
    input.write_all(commit.as_bytes()).await?;
    input.write_all(b"\n").await?;
    drop(input);
    let mut stdout = process
        .take_stdout()
        .context("pack-objects stdout unavailable")?;
    let mut prefix = Vec::with_capacity(32 * 1024);
    if stdout.read_buf(&mut prefix).await? == 0 {
        let status = process.wait().await?;
        anyhow::bail!("pack-objects did not generate a pack: {status}");
    }
    let chunks = stream::try_unfold(Some((process, stdout)), |state| async move {
        let Some((mut process, mut stdout)): Option<(GitProcess, _)> = state else {
            return Ok::<_, io::Error>(None);
        };
        let mut chunk = Vec::with_capacity(32 * 1024);
        if stdout.read_buf(&mut chunk).await? > 0 {
            return Ok(Some((
                Frame::data(Bytes::from(chunk)),
                Some((process, stdout)),
            )));
        }
        let status = process.wait().await?;
        let mut trailers = HeaderMap::new();
        trailers.insert(
            PACK_STATUS,
            HeaderValue::from_static(if status.success() {
                "complete"
            } else {
                "failed"
            }),
        );
        if !status.success() {
            eprintln!("CI source pack aborted: {status}");
        }
        Ok(Some((Frame::trailers(trailers), None)))
    });
    let first = stream::iter([Ok::<_, io::Error>(Frame::data(Bytes::from(prefix)))]);
    Ok(Body::new(StreamBody::new(first.chain(chunks))))
}

async fn read_workflow(repo: &ReadRepository, revision: &str, path: &str) -> Result<Vec<u8>> {
    ensure!(valid_revision(revision), "invalid pinned workflow revision");
    ensure!(
        path.split('/')
            .all(|part| !part.is_empty() && !matches!(part, "." | ".."))
            && !path.contains('\\')
            && !path.chars().any(char::is_control),
        "invalid workflow path"
    );
    ensure!(
        exact_commit(repo, revision).await?,
        "pinned workflow commit is unavailable"
    );
    let object = format!("{revision}:{path}");
    let mut process = repo.spawn_read(&["cat-file", "blob", &object])?;
    let mut bytes = Vec::new();
    process
        .take_stdout()
        .context("workflow stdout unavailable")?
        .take(MAX_WORKFLOW_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    ensure!(
        bytes.len() as u64 <= MAX_WORKFLOW_BYTES,
        "pinned workflow is too large"
    );
    ensure!(
        process.wait().await?.success(),
        "pinned workflow is unavailable"
    );
    Ok(bytes)
}

async fn exact_commit(repo: &ReadRepository, revision: &str) -> Result<bool> {
    Ok(repo
        .resolve_commit(revision)
        .await?
        .is_some_and(|commit| commit.eq_ignore_ascii_case(revision)))
}

fn source_unavailable(error: anyhow::Error) -> Response {
    eprintln!("CI job source unavailable: {error:#}");
    api_error(
        StatusCode::CONFLICT,
        "could not load the assigned Git source",
    )
}
