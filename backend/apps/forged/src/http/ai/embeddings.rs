use std::{collections::BTreeMap, time::Duration};

use anyhow::{Context, Result as AnyResult, ensure};
use axum::{
    Extension, Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use forged_store::{CodeEmbedding, Identity, ReadableRepository};
use futures_util::{StreamExt, pin_mut};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::{
    Provider, RepositoryState, api_error, configured, identify, private_response, provider_error,
    read_json,
    repositories::{access, context_error, recheck_access},
    truncate,
};

const FILES_PER_PASS: usize = 200;
const EMBEDDING_BATCH: usize = 8;
const REINDEX_DEADLINE: Duration = Duration::from_secs(10 * 60);

#[derive(Deserialize)]
struct SearchRequest {
    query: String,
    #[serde(default)]
    top_k: i32,
}

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/repos/{owner}/{name}/search/semantic", post(search))
        .route("/api/repos/{owner}/{name}/ai/reindex", post(reindex))
}

async fn search(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repo, actor) = access(&state, &headers, &owner, &name).await?;
    let provider = configured(&state)?;
    let input: SearchRequest = read_json(request, 8192).await?;
    let query = truncate(input.query.trim(), 4000);
    if query.is_empty() {
        return Err(api_error(StatusCode::BAD_REQUEST, "query required"));
    }
    let indexed = state
        .store
        .code_embedding_count(repo.id, actor.id, provider.embedding_model())
        .await
        .map_err(context_error)?;
    if indexed == 0 {
        return Ok(private_response(Json(json!({
            "hits": [], "indexed_count": 0, "hint": "Reindex this repository to enable semantic search.",
        })).into_response()));
    }
    recheck_access(&state, &headers, &repo, actor.id).await?;
    let vectors = provider
        .embed(&[query.to_owned()])
        .await
        .map_err(provider_error)?;
    let top_k = if input.top_k > 0 {
        input.top_k.min(100) as usize
    } else {
        10
    };
    let hits = state
        .store
        .semantic_code_search(
            repo.id,
            actor.id,
            provider.embedding_model(),
            &vectors[0],
            top_k,
        )
        .await
        .map_err(context_error)?;
    recheck_access(&state, &headers, &repo, actor.id).await?;
    Ok(private_response(
        Json(json!({
            "hits": hits, "indexed_count": indexed, "model": provider.embedding_model(),
        }))
        .into_response(),
    ))
}

async fn reindex(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    Extension(stop): Extension<CancellationToken>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = access(&state, &headers, &owner, &name).await?;
    if !repo.can_write {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "write access required to trigger reindex",
        ));
    }
    let provider = configured(&state)?.clone();
    let tasks = state.uploads.clone().ok_or_else(|| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "repository indexing is unavailable",
        )
    })?;
    let (root, id) = (state.repositories().to_owned(), repo.id);
    let lock =
        tokio::task::spawn_blocking(move || forged_git::lock_repository_embedding_index(&root, id))
            .await
            .map_err(|error| context_error(error.into()))?
            .map_err(|_| {
                api_error(
                    StatusCode::CONFLICT,
                    "repository indexing in progress or storage is busy",
                )
            })?;
    let indexed = state
        .store
        .code_embedding_count(repo.id, actor.id, provider.embedding_model())
        .await
        .map_err(context_error)?;
    tasks.spawn(async move {
        let _lock = lock;
        let work = build_index(&state, &provider, &repo, &actor, &headers);
        let result = tokio::select! {
            biased;
            _ = stop.cancelled() => return,
            result = tokio::time::timeout(REINDEX_DEADLINE, work) =>
                result.context("embedding index timed out").and_then(|result| result),
        };
        if let Err(error) = result {
            eprintln!("semantic index for repository {id} failed: {error:#}");
        }
    });
    Ok(private_response(
        (
            StatusCode::ACCEPTED,
            Json(json!({
                "queued": true, "max_files_pass": FILES_PER_PASS, "current_indexed": indexed,
                "hint": "Run again to index more changed files.",
            })),
        )
            .into_response(),
    ))
}

struct IndexInput {
    path: String,
    digest: String,
    text: String,
}

async fn build_index(
    state: &RepositoryState,
    provider: &Provider,
    repo: &ReadableRepository,
    actor: &Identity,
    headers: &HeaderMap,
) -> AnyResult<()> {
    recheck_writer(state, repo, actor, headers).await?;
    let existing = state
        .store
        .code_embedding_digests(repo.id, actor.id, provider.embedding_model())
        .await?;
    let (commit, inputs) = collect_files(state, repo, actor.id, &existing).await?;
    if inputs.is_empty() {
        return Ok(());
    }
    let mut embeddings = Vec::with_capacity(inputs.len());
    let mut inputs = inputs.into_iter();
    loop {
        let batch: Vec<_> = inputs.by_ref().take(EMBEDDING_BATCH).collect();
        if batch.is_empty() {
            break;
        }
        recheck_writer(state, repo, actor, headers).await?;
        let texts: Vec<_> = batch
            .iter()
            .map(|file| truncate(&file.text, 12_000).to_owned())
            .collect();
        let vectors = provider
            .embed(&texts)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        embeddings.extend(
            batch
                .into_iter()
                .zip(vectors)
                .map(|(file, vector)| CodeEmbedding {
                    path: file.path,
                    digest: file.digest,
                    snippet: truncate(&file.text, 800).to_owned(),
                    vector,
                }),
        );
    }
    recheck_writer(state, repo, actor, headers).await?;
    let (_, git) = state
        .open_authorized(repo.clone(), Some(actor.id), false)
        .await
        .map_err(|_| anyhow::anyhow!("repository is unavailable"))?;
    let (_, method) = identify(state, headers)
        .await
        .map_err(|_| anyhow::anyhow!("index authorization expired"))?;
    let credential = method
        .account(headers)
        .context("index authorization expired")?;
    let same_tip = async {
        Ok(git
            .resolve_branch_commit(&repo.default_branch)
            .await?
            .as_deref()
            == Some(commit.as_str()))
    };
    let committed = state
        .store
        .save_code_embeddings(
            repo,
            actor,
            credential,
            provider.embedding_model(),
            &embeddings,
            same_tip,
        )
        .await
        .map_err(|error| anyhow::anyhow!("persist embedding index: {error:?}"))?;
    ensure!(committed, "repository branch advanced during indexing");
    Ok(())
}

async fn collect_files(
    state: &RepositoryState,
    repo: &ReadableRepository,
    actor: i64,
    existing: &BTreeMap<String, String>,
) -> AnyResult<(String, Vec<IndexInput>)> {
    let (_, git) = state
        .open_authorized(repo.clone(), Some(actor), false)
        .await
        .map_err(|_| anyhow::anyhow!("repository is unavailable"))?;
    let Some(commit) = git.resolve_branch_commit(&repo.default_branch).await? else {
        return Ok((String::new(), Vec::new()));
    };
    let mut files = Vec::new();
    {
        let file_stream = crate::repository_index::text_files(&git, &commit).await?;
        pin_mut!(file_stream);
        while let Some(input) = file_stream.next().await {
            let input = input?;
            if input.content.is_empty() || input.content.len() > 65536 {
                continue;
            }
            let digest = hex::encode(Sha256::digest(input.content.as_bytes()));
            if existing.get(&input.path) == Some(&digest) {
                continue;
            }
            files.push(IndexInput {
                path: input.path,
                digest,
                text: input.content,
            });
            if files.len() == FILES_PER_PASS {
                break;
            }
        }
    }
    Ok((commit, files))
}

async fn recheck_writer(
    state: &RepositoryState,
    repo: &ReadableRepository,
    actor: &Identity,
    headers: &HeaderMap,
) -> AnyResult<()> {
    let (current, current_actor) = access(state, headers, &repo.namespace, &repo.name)
        .await
        .map_err(|_| anyhow::anyhow!("repository indexing authorization expired"))?;
    ensure!(
        current_actor.id == actor.id
            && current.id == repo.id
            && current.can_write
            && current.default_branch == repo.default_branch,
        "repository indexing authorization or default branch changed"
    );
    Ok(())
}
