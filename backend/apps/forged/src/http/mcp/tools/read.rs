use std::time::Duration;

use anyhow::Context;
use forged_git::ReadRepository;
use forged_store::{MAX_SEARCH_QUERY_BYTES, ReadableRepository};
use serde::Deserialize;
use serde_json::Value;
use tokio::io::AsyncReadExt;

use crate::http::{browse, repository::RepositoryState};

use super::{
    Repository, RpcError, TEXT_LIMIT, TRUNCATED, decode, failed, lines, response_error, unavailable,
};

#[derive(Deserialize)]
struct Files {
    #[serde(flatten)]
    repository: Repository,
    #[serde(default, rename = "ref")]
    reference: String,
    #[serde(default)]
    path: String,
}

#[derive(Deserialize)]
struct Search {
    query: String,
}

#[derive(Deserialize)]
struct Discussion {
    #[serde(flatten)]
    repository: Repository,
    state: Option<String>,
}

pub(super) async fn execute(
    state: &RepositoryState,
    actor: i64,
    name: &str,
    args: Value,
) -> Result<String, RpcError> {
    match name {
        "list_repos" => {
            let repos = state
                .store
                .visible_repositories(actor)
                .await
                .map_err(unavailable)?;
            Ok(lines(
                repos
                    .into_iter()
                    .map(|r| format!("{}/{} — {}\n", r.namespace, r.name, r.description)),
                "",
            ))
        }
        "list_files" | "read_file" => {
            let input: Files = decode(args)?;
            tokio::time::timeout(
                Duration::from_secs(25),
                files(state, actor, input, name == "read_file"),
            )
            .await
            .map_err(|_| failed("repository read timed out"))?
        }
        "search_code" => {
            let input: Search = decode(args)?;
            if input.query.trim().len() > MAX_SEARCH_QUERY_BYTES || input.query.contains('\0') {
                return Err(RpcError::InvalidParams);
            }
            let hits = state
                .store
                .search_indexed_code(Some(actor), &input.query, 30)
                .await
                .map_err(unavailable)?;
            Ok(lines(
                hits.into_iter().map(|hit| {
                    format!(
                        "{}/{} @ {} — {}\n  {}\n",
                        hit.owner,
                        hit.repo,
                        hit.path,
                        hit.reference,
                        hit.snippet.replace('\n', " ")
                    )
                }),
                "(no matches)",
            ))
        }
        "list_prs" | "list_issues" => {
            let input: Discussion = decode(args)?;
            let repo = lookup(state, actor, &input.repository).await?;
            let filter = input
                .state
                .as_deref()
                .filter(|value| !value.is_empty())
                .unwrap_or("open");
            if name == "list_prs" {
                let pulls = state
                    .store
                    .list_pull_requests(repo.id, filter)
                    .await
                    .map_err(unavailable)?;
                Ok(lines(
                    pulls.into_iter().map(|pr| {
                        format!(
                            "#{} [{}] {} — {} → {} by {}\n",
                            pr.number,
                            pr.state,
                            pr.title,
                            pr.source_branch,
                            pr.target_branch,
                            pr.author
                        )
                    }),
                    "(none)",
                ))
            } else {
                let issues = state
                    .store
                    .repository_issues(repo.id, Some(actor), filter)
                    .await
                    .map_err(unavailable)?;
                Ok(lines(
                    issues.into_iter().map(|issue| {
                        format!(
                            "#{} [{}] {} — by {}\n",
                            issue.number, issue.state, issue.title, issue.author
                        )
                    }),
                    "(none)",
                ))
            }
        }
        _ => Err(RpcError::InvalidParams),
    }
}

async fn lookup(
    state: &RepositoryState,
    actor: i64,
    locator: &Repository,
) -> Result<ReadableRepository, RpcError> {
    match state
        .lookup(&locator.owner, &locator.name, Some(actor), false)
        .await
    {
        Ok(repository) => Ok(repository),
        Err(response) => Err(response_error(response).await),
    }
}

async fn files(
    state: &RepositoryState,
    actor: i64,
    input: Files,
    read_file: bool,
) -> Result<String, RpcError> {
    let repository = lookup(state, actor, &input.repository).await?;
    let (repository, git) = match state.open_authorized(repository, Some(actor), false).await {
        Ok(value) => value,
        Err(response) => return Err(response_error(response).await),
    };
    let reference = if input.reference.is_empty() {
        &repository.default_branch
    } else {
        &input.reference
    };
    let commit = git
        .resolve_commit(reference)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| failed("reference not found"))?;
    if read_file {
        return blob(&git, &commit, input.path.trim_start_matches('/')).await;
    }
    let entries = browse::list_tree(&git, &commit, input.path.trim_matches('/'))
        .await
        .map_err(unavailable)?
        .ok_or_else(|| failed("directory not found"))?;
    Ok(lines(
        entries.into_iter().map(|entry| {
            let kind = if entry.kind == "tree" { "d" } else { "f" };
            format!("{kind}  {}\n", entry.name)
        }),
        "",
    ))
}

async fn blob(git: &ReadRepository, commit: &str, path: &str) -> Result<String, RpcError> {
    if !browse::valid_path(path) {
        return Err(RpcError::InvalidParams);
    }
    let object = format!("{commit}:{path}");
    if !browse::object_has_type(git, &object, b"blob\n")
        .await
        .map_err(unavailable)?
    {
        return Err(failed("file not found"));
    }
    let mut child = git
        .spawn_read(&["cat-file", "blob", &object])
        .await
        .map_err(unavailable)?;
    let mut bytes = Vec::new();
    child
        .take_stdout()
        .context("missing Git file output")
        .map_err(unavailable)?
        .take((TEXT_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .context("read Git file")
        .map_err(unavailable)?;
    if bytes.len() > TEXT_LIMIT {
        // Dropping GitProcess terminates and reaps a producer that still has data.
        bytes.truncate(TEXT_LIMIT);
        Ok(format!("{}{TRUNCATED}", String::from_utf8_lossy(&bytes)))
    } else {
        let status = child
            .wait()
            .await
            .context("finish Git file read")
            .map_err(unavailable)?;
        if !status.success() {
            return Err(failed("could not read file"));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}
