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

const SOURCE_BASE: &str = "x-forge-source-base";
const PACK_STATUS: &str = "x-forged-pack-status";
const MAX_WORKFLOW_BYTES: u64 = 1 << 20;

#[derive(serde::Deserialize)]
pub(super) struct Asset {
    path: String,
}

pub(super) async fn lfs(
    State(state): State<RunnerService>,
    Path(id): Path<String>,
    headers: HeaderMap,
    axum::extract::Query(asset): axum::extract::Query<Asset>,
) -> Result<Response, Response> {
    let (access, initial) = state.running_job(&headers, &id).await?;
    let (job, repo) = open_repository(&state, &access, &initial).await?;
    if !valid_revision(&job.commit_sha)
        || !super::super::browse::valid_path(&asset.path)
        || asset.path.len() > 4096
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid job source path",
        ));
    }
    let object = format!("{}:{}", job.commit_sha, asset.path);
    let bytes = read_blob(&repo, &object, 1024)
        .await
        .map_err(source_unavailable)?;
    let (oid, _) = forged_runner::lfs_pointer(&bytes)
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "not an LFS pointer"))?;
    state.context(&access).await?;
    let reader = super::super::lfs::Reader {
        store: &state.store,
        data_dir: &state.data_dir,
        s3: state.s3.as_ref(),
        touch: Some(state.lfs_downloads.clone()),
    };
    Ok(private_response(
        reader
            .download(job.repo_id, oid, &axum::http::Method::GET, &headers)
            .await,
    ))
}

pub(super) async fn pack(
    State(state): State<RunnerService>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (access, initial) = state.running_job(&headers, &id).await?;
    let (job, repo) = open_repository(&state, &access, &initial).await?;
    if !valid_revision(&job.commit_sha) {
        return Err(api_error(StatusCode::CONFLICT, "job has no valid commit"));
    }
    let response = source_response(&repo, &job.commit_sha, &headers)
        .await
        .map_err(source_unavailable)?;
    state.context(&access).await?;
    Ok(private_response(response))
}

async fn source_response(
    repo: &ReadRepository,
    commit: &str,
    headers: &HeaderMap,
) -> Result<Response> {
    let requested = headers
        .get(SOURCE_BASE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let mut ids = vec![commit];
    let mut base = None;
    for value in requested.split(',').take(2).map(str::trim) {
        if value.eq_ignore_ascii_case(commit) {
            base = Some(value);
            ids.truncate(1);
            break;
        }
        if value.len() == commit.len() && valid_revision(value) && !ids.contains(&value) {
            ids.push(value);
        }
    }
    let ancestor = repo.checkout_base(&ids).await?;
    let base = base.or(ancestor);
    let mut response = if base.is_some_and(|value| value.eq_ignore_ascii_case(commit)) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (
            [
                (header::CONTENT_TYPE, "application/x-git-packed-objects"),
                (header::TRAILER, PACK_STATUS),
            ],
            pack_body(repo, commit, base).await?,
        )
            .into_response()
    };
    if let Some(base) = base {
        response
            .headers_mut()
            .insert(SOURCE_BASE, HeaderValue::from_str(base)?);
    }
    Ok(response)
}

pub(super) async fn workflow(
    State(state): State<RunnerService>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (access, initial) = state.running_job(&headers, &id).await?;
    let (job, repo) = open_repository(&state, &access, &initial).await?;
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
    initial: &RunnerJobContext,
) -> Result<(RunnerJobContext, ReadRepository), Response> {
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

async fn pack_body(repo: &ReadRepository, commit: &str, base: Option<&str>) -> Result<Body> {
    let mut process = repo.spawn_source_pack().await?;
    let mut input = process
        .take_stdin()
        .context("pack-objects stdin unavailable")?;
    input.write_all(commit.as_bytes()).await?;
    input.write_all(b"\n").await?;
    if let Some(base) = base {
        input.write_all(format!("^{base}\n").as_bytes()).await?;
    }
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
        repo.exact_commits(&[revision]).await?[0],
        "pinned workflow commit is unavailable"
    );
    let object = format!("{revision}:{path}");
    read_blob(repo, &object, MAX_WORKFLOW_BYTES).await
}
async fn read_blob(repo: &ReadRepository, object: &str, limit: u64) -> Result<Vec<u8>> {
    let mut process = repo.spawn_read(&["cat-file", "blob", object]).await?;
    let mut bytes = Vec::new();
    process
        .take_stdout()
        .context("source blob stdout unavailable")?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .await?;
    ensure!(bytes.len() as u64 <= limit, "source blob is too large");
    ensure!(
        process.wait().await?.success(),
        "source blob is unavailable"
    );
    Ok(bytes)
}

fn source_unavailable(error: anyhow::Error) -> Response {
    eprintln!("CI job source unavailable: {error:#}");
    api_error(
        StatusCode::CONFLICT,
        "could not load the assigned Git source",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use forged_git::{
        FileChange, FileChangeRequest, RepositoryLayout, lock_repository_for_read,
        provision_repository,
    };
    use std::time::Duration;

    async fn object_count(response: Response) -> Result<u32> {
        let pack = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        assert_eq!(&pack[..4], b"PACK");
        Ok(u32::from_be_bytes(pack[8..12].try_into()?))
    }

    #[tokio::test]
    async fn only_exact_ancestors_reduce_the_assigned_source_pack() -> Result<()> {
        let root = tempfile::tempdir()?;
        provision_repository(
            root.path().to_owned(),
            "team".into(),
            "source".into(),
            1,
            RepositoryLayout::Id,
        )
        .await
        .expect("provision repository")
        .complete(true)
        .await?;
        let lock = lock_repository_for_read(root.path(), 1, Duration::from_secs(5)).await?;
        let repo = lock
            .open("team", "source")
            .await?
            .context("missing repository")?;
        let mut base = repo
            .prepare_initial_commit(&[("one", "one")], "author", "author@example.test", "base")
            .await?;
        base.promote().await?;
        let mut tip = repo
            .prepare_file_change(FileChangeRequest {
                before: base.oid(),
                path: "two",
                edit: FileChange::Create("two"),
                author_name: "author",
                author_email: "author@example.test",
                message: "next",
            })
            .await?;
        tip.promote().await?;
        let mut headers = HeaderMap::new();
        let full = source_response(&repo, tip.oid(), &headers).await?;
        assert!(!full.headers().contains_key(SOURCE_BASE));
        assert_eq!(object_count(full).await?, 6);

        headers.insert(SOURCE_BASE, base.oid().parse()?);
        let next = source_response(&repo, tip.oid(), &headers).await?;
        assert_eq!(next.headers()[SOURCE_BASE], base.oid());
        assert_eq!(object_count(next).await?, 3);
        let mut head = repo
            .prepare_file_change(FileChangeRequest {
                before: tip.oid(),
                path: "three",
                edit: FileChange::Create("three"),
                author_name: "author",
                author_email: "author@example.test",
                message: "head",
            })
            .await?;
        head.promote().await?;
        let older = source_response(&repo, head.oid(), &headers).await?;
        assert_eq!(older.headers()[SOURCE_BASE], base.oid());
        assert_eq!(object_count(older).await?, 6);
        headers.insert(
            SOURCE_BASE,
            format!("{},{}", base.oid(), tip.oid()).parse()?,
        );
        let closest = source_response(&repo, head.oid(), &headers).await?;
        assert_eq!(closest.headers()[SOURCE_BASE], tip.oid());
        assert_eq!(object_count(closest).await?, 3);
        let same = source_response(&repo, base.oid(), &headers).await?;
        assert_eq!(same.status(), StatusCode::NO_CONTENT);
        assert_eq!(same.headers()[SOURCE_BASE], base.oid());

        headers.insert(
            SOURCE_BASE,
            format!("{},{}", tip.oid(), base.oid()).parse()?,
        );
        let fallback = source_response(&repo, base.oid(), &headers).await?;
        assert_eq!(fallback.status(), StatusCode::NO_CONTENT);
        assert_eq!(fallback.headers()[SOURCE_BASE], base.oid());
        headers.insert(
            SOURCE_BASE,
            format!("{},{}", base.oid(), tip.oid()).parse()?,
        );
        let cached = source_response(&repo, tip.oid(), &headers).await?;
        assert_eq!(cached.status(), StatusCode::NO_CONTENT);
        assert_eq!(cached.headers()[SOURCE_BASE], tip.oid());

        for rejected in [tip.oid(), "HEAD", &"f".repeat(40)] {
            headers.insert(SOURCE_BASE, rejected.parse()?);
            let response = source_response(&repo, base.oid(), &headers).await?;
            assert!(!response.headers().contains_key(SOURCE_BASE));
            assert_eq!(object_count(response).await?, 3);
        }
        Ok(())
    }
}
