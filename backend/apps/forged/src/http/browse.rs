use super::{api_error, archives::stream_git_body};
use anyhow::{Context, Result, ensure};
use axum::Json;
use axum::body::Body;
use axum::http::{StatusCode, header::CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use forged_git::{Commit, ReadRepository};
use forged_store::ReadableRepository;
use serde::Serialize;
use std::collections::HashSet;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

#[derive(Serialize)]
struct Branch {
    name: String,
    commit: String,
}

pub(super) async fn branches(repo: &ReadRepository) -> Response {
    match list_branches(repo).await {
        Ok(branches) => Json(branches).into_response(),
        Err(error) => browse_failed(error),
    }
}

async fn list_branches(repo: &ReadRepository) -> Result<Vec<Branch>> {
    let (status, output) = repo
        .read_output(&[
            "for-each-ref",
            "--sort=refname",
            "--format=%(refname:strip=2)%00%(objectname)%00%(symref)",
            "refs/heads/",
        ])
        .await?;
    ensure!(status.success(), "git for-each-ref failed: {status}");
    output
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut fields = line.split(|byte| *byte == 0);
            let name = fields.next().context("missing branch name")?;
            let commit = fields.next().context("missing branch object ID")?;
            let symbolic = fields.next().context("missing branch target")?;
            let commit = std::str::from_utf8(commit)?;
            Ok(Branch {
                name: String::from_utf8_lossy(name).into_owned(),
                commit: if symbolic.is_empty() {
                    commit.to_owned()
                } else {
                    "0".repeat(commit.len())
                },
            })
        })
        .collect()
}

pub(super) async fn commits(
    repo: &ReadRepository,
    metadata: &ReadableRepository,
    query: Option<&str>,
) -> Response {
    let mut reference = None;
    let mut limit = None;
    for (key, value) in url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
        match key.as_ref() {
            "ref" => {
                reference.get_or_insert(value);
            }
            "limit" => {
                limit.get_or_insert(value);
            }
            _ => {}
        }
    }
    let reference = reference
        .as_deref()
        .filter(|value| !value.is_empty())
        .unwrap_or(&metadata.default_branch);
    let limit = limit
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| (1..=200).contains(value))
        .unwrap_or(30);

    match repo.resolve_commit(reference).await {
        Ok(Some(commit)) => match list_commits(repo, commit, limit).await {
            Ok(commits) => Json(commits).into_response(),
            Err(error) => browse_failed(error),
        },
        Ok(None) => Json(Vec::<Commit>::new()).into_response(),
        Err(error) => browse_failed(error),
    }
}

async fn list_commits(repo: &ReadRepository, start: String, limit: usize) -> Result<Vec<Commit>> {
    let mut child = repo.spawn_read_with_input(&["cat-file", "--batch"])?;
    let mut input = child
        .take_stdin()
        .context("git cat-file stdin unavailable")?;
    let mut output = BufReader::new(
        child
            .take_stdout()
            .context("git cat-file stdout unavailable")?,
    );
    let mut commits = Vec::new();
    let mut seen = HashSet::new();
    let mut pending = vec![start];
    while commits.len() < limit {
        let Some(hash) = pending.pop() else { break };
        if !seen.insert(hash.clone()) {
            continue;
        }
        input.write_all(hash.as_bytes()).await?;
        input.write_all(b"\n").await?;

        let mut header = String::new();
        output.read_line(&mut header).await?;
        let mut fields = header.split_ascii_whitespace();
        ensure!(
            fields.next() == Some(hash.as_str()) && fields.next() == Some("commit"),
            "git cat-file returned an unexpected commit"
        );
        let size: u64 = fields
            .next()
            .context("missing commit object size")?
            .parse()?;
        let mut object = Vec::new();
        (&mut output).take(size).read_to_end(&mut object).await?;
        ensure!(
            object.len() as u64 == size && output.read_u8().await? == b'\n',
            "incomplete Git commit object"
        );

        let (commit, parents) = Commit::decode(hash, &object)?;
        commits.push(commit);
        // The Go history walks a merge's parents in commit order, descending
        // the first parent's history before visiting the remaining parents.
        pending.extend(parents.into_iter().rev());
    }
    drop(input);
    let status = child.wait().await?;
    ensure!(status.success(), "git cat-file failed: {status}");
    Ok(commits)
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct TreeEntry {
    pub(super) name: String,
    #[serde(rename = "Type")]
    pub(super) kind: &'static str,
    mode: String,
    pub(super) hash: String,
    pub(super) size: i64,
}

pub(super) async fn tree(repo: &ReadRepository, reference: &str, subpath: &str) -> Response {
    let commit = match repo.resolve_commit(reference).await {
        Ok(Some(commit)) => commit,
        Ok(None) => return not_found(),
        Err(error) => return browse_failed(error),
    };
    let subpath = subpath.trim_matches('/');
    match list_tree(repo, &commit, subpath).await {
        Ok(Some(entries)) => Json(entries).into_response(),
        Ok(None) => not_found(),
        Err(error) => browse_failed(error),
    }
}

pub(super) async fn list_tree(
    repo: &ReadRepository,
    commit: &str,
    path: &str,
) -> Result<Option<Vec<TreeEntry>>> {
    let tree = if path.is_empty() {
        commit.to_owned()
    } else {
        if !valid_path(path) {
            return Ok(None);
        }
        let tree = format!("{commit}:{path}");
        // A gitlink can name a commit present in this repository. ls-tree
        // would dereference it, while the browsing API lists only directories.
        if !object_has_type(repo, &tree, b"tree\n").await? {
            return Ok(None);
        }
        tree
    };
    let (status, output) = repo.read_output(&["ls-tree", "-zl", &tree]).await?;
    ensure!(status.success(), "git ls-tree failed: {status}");
    let mut entries = output
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(parse_tree_entry)
        .collect::<Result<Vec<_>>>()?;
    entries.sort_by(|left, right| {
        right
            .kind
            .cmp(left.kind)
            .then_with(|| left.name.cmp(&right.name))
    });
    Ok(Some(entries))
}

fn parse_tree_entry(entry: &[u8]) -> Result<TreeEntry> {
    let mut fields = entry.splitn(2, |byte| *byte == b'\t');
    let metadata = std::str::from_utf8(fields.next().context("missing tree entry metadata")?)?;
    let name = fields.next().context("missing tree entry name")?;
    let mut fields = metadata.split_ascii_whitespace();
    let mode = u32::from_str_radix(fields.next().context("missing tree entry mode")?, 8)?;
    let kind = match fields.next() {
        Some("blob") => "blob",
        Some("tree" | "commit") => "tree",
        _ => anyhow::bail!("unrecognized tree entry type"),
    };
    let hash = fields.next().context("missing tree entry ID")?;
    let size = fields.next().context("missing tree entry size")?;
    Ok(TreeEntry {
        name: String::from_utf8_lossy(name).into_owned(),
        kind,
        mode: format!("{mode:07o}"),
        hash: hash.to_owned(),
        size: if kind == "blob" && size != "BAD" {
            size.parse()?
        } else {
            0
        },
    })
}

pub(super) async fn blob(repo: &ReadRepository, reference: &str, path: &str) -> Response {
    let path = path.trim_start_matches('/');
    if !valid_path(path) {
        return not_found();
    }
    let commit = match repo.resolve_commit(reference).await {
        Ok(Some(commit)) => commit,
        Ok(None) => return not_found(),
        Err(error) => return browse_failed(error),
    };
    let object = format!("{commit}:{path}");
    match blob_body(repo, &object).await {
        Ok(Some(body)) => ([(CONTENT_TYPE, "application/octet-stream")], body).into_response(),
        Ok(None) => not_found(),
        Err(error) => browse_failed(error),
    }
}

async fn blob_body(repo: &ReadRepository, object: &str) -> Result<Option<Body>> {
    if !object_has_type(repo, object, b"blob\n").await? {
        return Ok(None);
    }
    let process = repo.spawn_read(&["cat-file", "blob", object])?;
    Ok(Some(
        stream_git_body(process).await?.unwrap_or_else(Body::empty),
    ))
}

pub(super) async fn object_has_type(
    repo: &ReadRepository,
    object: &str,
    expected: &[u8],
) -> Result<bool> {
    let (status, kind) = repo.read_output(&["cat-file", "-t", object]).await?;
    if status.code() == Some(128) {
        return Ok(false);
    }
    ensure!(status.success(), "git cat-file failed: {status}");
    Ok(kind == expected)
}

pub(super) fn valid_path(path: &str) -> bool {
    !path.contains('\0')
        && path.split('/').all(|component| {
            !matches!(component, "" | "." | "..") && !component.eq_ignore_ascii_case(".git")
        })
}

fn not_found() -> Response {
    api_error(StatusCode::NOT_FOUND, "not found")
}

fn browse_failed(error: anyhow::Error) -> Response {
    eprintln!("could not read repository: {error:#}");
    api_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "could not read repository",
    )
}
