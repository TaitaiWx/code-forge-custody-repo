use super::{api_error, archives::stream_git_body};
use anyhow::{Context, Result, ensure};
use axum::Json;
use axum::body::{Body, Bytes};
use axum::http::{StatusCode, header::CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use forged_git::{Commit, CompareError, GitProcess, ReadRepository};
use forged_store::ReadableRepository;
use futures_util::{TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt};
use tokio_util::io::StreamReader;

mod tree_index;

#[derive(Serialize)]
struct Branch {
    name: String,
    commit: String,
}

pub(super) async fn branches(repo: &ReadRepository, query: ListingQuery) -> Response {
    let args = &[
        "for-each-ref",
        "--sort=refname",
        "--format=%(refname:strip=2)%00%(objectname)%00%(symref)",
        "refs/heads/",
    ];
    if query.paged() {
        return listing_page(repo, None, args, b'\n', &query, parse_branch, |record| {
            query
                .focus
                .as_ref()
                .is_some_and(|name| record.split(|b| *b == 0).next() == Some(name.as_bytes()))
        })
        .await
        .map(|page| Json(page).into_response())
        .unwrap_or_else(|err| err);
    }
    stream_listing(repo.spawn_read(args).await, b'\n', parse_branch, Pass::All)
        .await
        .unwrap_or_else(browse_failed)
}

fn parse_branch(line: &[u8]) -> Result<Branch> {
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
}

#[derive(Deserialize)]
pub(super) struct ListingQuery {
    page: Option<u32>,
    per_page: Option<u16>,
    focus: Option<String>,
}

impl ListingQuery {
    fn paged(&self) -> bool {
        self.page.is_some() || self.per_page.is_some()
    }
}

#[derive(Serialize)]
struct Listing<T> {
    items: Vec<T>,
    total: u64,
    focus: Option<T>,
}

fn is_blob(record: &[u8]) -> bool {
    record.get(6..12) == Some(b" blob ")
}

async fn listing_reader(process: GitProcess) -> Result<impl tokio::io::AsyncBufRead + Unpin> {
    let body = stream_git_body(process).await?.unwrap_or_else(Body::empty);
    Ok(StreamReader::new(
        body.into_data_stream().map_err(std::io::Error::other),
    ))
}

async fn next_record(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
    delimiter: u8,
    record: &mut Vec<u8>,
) -> Result<bool> {
    record.clear();
    if reader.take(64 * 1024).read_until(delimiter, record).await? == 0 {
        return Ok(false);
    }
    ensure!(
        record.pop() == Some(delimiter),
        "oversized or incomplete Git listing entry"
    );
    Ok(true)
}

async fn listing_page<T>(
    repo: &ReadRepository,
    cache_key: Option<(i64, &str)>,
    args: &[&str],
    delimiter: u8,
    query: &ListingQuery,
    parse: fn(&[u8]) -> Result<T>,
    focus: impl Fn(&[u8]) -> bool,
) -> Result<Listing<T>, Response> {
    let page = query.page.unwrap_or(1);
    let size = query.per_page.unwrap_or(100);
    if page == 0 || !(1..=200).contains(&size) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "expected page >= 1 and per_page between 1 and 200",
        ));
    }
    async {
        let start = u64::from(page - 1) * u64::from(size);
        let range = start..start + u64::from(size);
        let slot = cache_key.map(tree_index::slot);
        let mut cache = match &slot {
            Some(slot) => Some(slot.lock().await),
            None => None,
        };
        if let Some(index) = cache.as_deref().and_then(Option::as_ref).cloned() {
            drop(cache);
            return index.page(range, parse).await;
        }
        let mut builder = cache.as_ref().map(|_| tree_index::Builder::default());
        let mut listing = Listing {
            items: Vec::new(),
            total: 0,
            focus: None,
        };
        let mut reader = listing_reader(repo.spawn_read(args).await?).await?;
        let mut record = Vec::new();
        let mut file_count = 0;
        while next_record(&mut reader, delimiter, &mut record).await? {
            let is_focus = listing.focus.is_none() && focus(&record);
            if is_focus {
                listing.focus = Some(parse(&record)?);
            }
            if let Some(index) = &mut builder
                && index.append(&record, is_focus).await.is_err()
            {
                builder = None;
            }
            if cache_key.is_some() && is_blob(&record) {
                file_count += 1;
            } else if range.contains(&(listing.total - file_count)) {
                listing.items.push(parse(&record)?);
            }
            listing.total += 1;
        }
        if let (Some(slot), Some(builder)) = (cache.as_deref_mut(), builder)
            && let Ok(index) = builder.finish().await
        {
            let index = std::sync::Arc::new(index);
            *slot = Some(index.clone());
            drop(cache);
            index.append_files(range, parse, &mut listing.items).await?;
            return Ok(listing);
        }
        // If the tree outgrows the index, only the file offset needs a second pass.
        let directories = listing.total - file_count;
        if file_count > 0 && range.end > directories && range.start < listing.total {
            let mut reader = listing_reader(repo.spawn_read(args).await?).await?;
            let mut position = directories;
            while position < range.end && next_record(&mut reader, delimiter, &mut record).await? {
                if is_blob(&record) {
                    if position >= range.start {
                        listing.items.push(parse(&record)?);
                    }
                    position += 1;
                }
            }
        }
        Ok(listing)
    }
    .await
    .map_err(browse_failed)
}

enum Pass {
    All,
    Directories(ReadRepository, String),
    Files,
}

async fn stream_listing<T: Serialize + 'static>(
    process: Result<GitProcess>,
    delimiter: u8,
    parse: fn(&[u8]) -> Result<T>,
    pass: Pass,
) -> Result<Response> {
    let reader = listing_reader(process?).await?;
    let state = (reader, Vec::new(), true, pass);
    let chunks = stream::try_unfold(Some(state), move |state| async move {
        let Some((mut reader, mut record, mut first, mut pass)) = state else {
            return Ok::<_, anyhow::Error>(None);
        };
        let mut bytes = Vec::with_capacity(32 * 1024);
        while bytes.len() < 32 * 1024 {
            if !next_record(&mut reader, delimiter, &mut record).await? {
                if let Pass::Directories(source, tree) = pass {
                    reader = listing_reader(source.spawn_read(&["ls-tree", "-zl", &tree]).await?)
                        .await?;
                    pass = Pass::Files;
                    continue;
                }
                if first {
                    bytes.push(b'[');
                }
                bytes.push(b']');
                return Ok(Some((Bytes::from(bytes), None)));
            }
            match pass {
                Pass::Directories(..) if is_blob(&record) => continue,
                Pass::Files if !is_blob(&record) => continue,
                _ => {}
            }
            bytes.push(if first { b'[' } else { b',' });
            first = false;
            serde_json::to_writer(&mut bytes, &parse(&record)?)?;
        }
        Ok(Some((
            Bytes::from(bytes),
            Some((reader, record, first, pass)),
        )))
    });
    Ok((
        [(CONTENT_TYPE, "application/json")],
        Body::from_stream(chunks),
    )
        .into_response())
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
        Ok(Some(commit)) => match repo.list_commits(commit, limit).await {
            Ok(commits) => Json(commits).into_response(),
            Err(error) => browse_failed(error),
        },
        Ok(None) => Json(Vec::<Commit>::new()).into_response(),
        Err(error) => browse_failed(error),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct TreeEntry {
    pub(super) name: String,
    #[serde(rename = "Type")]
    pub(super) kind: &'static str,
    mode: String,
    pub(super) hash: String,
    pub(super) size: u64,
}

pub(super) async fn tree(
    repo: ReadRepository,
    repo_id: i64,
    reference: &str,
    subpath: &str,
    query: ListingQuery,
) -> Response {
    let commit = match repo.resolve_commit(reference).await {
        Ok(Some(commit)) => commit,
        Ok(None) => return not_found(),
        Err(error) => return browse_failed(error),
    };
    let subpath = subpath.trim_matches('/');
    if query.paged() {
        let tree = match validated_tree(&repo, &commit, subpath).await {
            Ok(Some(tree)) => tree,
            Ok(None) => return not_found(),
            Err(error) => return browse_failed(error),
        };
        let mut listing = match listing_page(
            &repo,
            Some((repo_id, &tree)),
            &["ls-tree", "-z", &tree],
            0,
            &query,
            |entry| parse_entry(entry, false),
            |record| {
                subpath.is_empty()
                    && is_blob(record)
                    && record
                        .splitn(2, |b| *b == b'\t')
                        .nth(1)
                        .is_some_and(|name| {
                            name.eq_ignore_ascii_case(b"readme")
                                || name.eq_ignore_ascii_case(b"readme.md")
                                || name.eq_ignore_ascii_case(b"readme.markdown")
                        })
            },
        )
        .await
        {
            Ok(listing) => listing,
            Err(response) => return response,
        };
        let blobs = listing
            .items
            .iter_mut()
            .chain(&mut listing.focus)
            .filter(|entry| entry.kind == "blob");
        let mut ids = String::new();
        let mut entries = Vec::new();
        for entry in blobs {
            ids.push_str(&entry.hash);
            ids.push('\n');
            entries.push(entry);
        }
        let sizes = match repo.object_sizes(&ids).await {
            Ok(sizes) => sizes,
            Err(error) => return browse_failed(error),
        };
        for (entry, size) in entries.into_iter().zip(sizes) {
            entry.size = size;
        }
        return Json(listing).into_response();
    }
    match list_tree(&repo, &commit, subpath).await {
        Ok(Some(entries)) => Json(entries).into_response(),
        Ok(None) => not_found(),
        Err(error) if matches!(error.downcast_ref(), Some(CompareError::TooLarge)) => {
            let tree = tree_spec(&commit, subpath);
            stream_listing(
                repo.spawn_read(&["ls-tree", "-z", &tree]).await,
                0,
                parse_tree_entry,
                Pass::Directories(repo, tree),
            )
            .await
            .unwrap_or_else(browse_failed)
        }
        Err(error) => browse_failed(error),
    }
}

fn tree_spec(commit: &str, path: &str) -> String {
    if path.is_empty() {
        commit.to_owned()
    } else {
        format!("{commit}:{path}")
    }
}

async fn validated_tree(repo: &ReadRepository, commit: &str, path: &str) -> Result<Option<String>> {
    let tree = tree_spec(commit, path);
    if !path.is_empty() && (!valid_path(path) || !object_has_type(repo, &tree, b"tree\n").await?) {
        return Ok(None);
    }
    Ok(Some(tree))
}

pub(super) async fn list_tree(
    repo: &ReadRepository,
    commit: &str,
    path: &str,
) -> Result<Option<Vec<TreeEntry>>> {
    let Some(tree) = validated_tree(repo, commit, path).await? else {
        return Ok(None);
    };
    let (status, output) = repo.read_listing(&["ls-tree", "-zl", &tree]).await?;
    ensure!(status.success(), "git ls-tree failed: {status}");
    let mut entries = output
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(parse_tree_entry)
        .collect::<Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.kind == "blob");
    Ok(Some(entries))
}

fn parse_tree_entry(entry: &[u8]) -> Result<TreeEntry> {
    parse_entry(entry, true)
}

fn parse_entry(entry: &[u8], with_size: bool) -> Result<TreeEntry> {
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
    let size = if with_size && kind == "blob" {
        fields.next().context("missing tree entry size")?
    } else {
        "0"
    };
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
        Ok(Some(body)) => (
            [
                ("content-type", "application/octet-stream"),
                ("x-forge-commit", commit.as_str()),
            ],
            body,
        )
            .into_response(),
        Ok(None) => not_found(),
        Err(error) => browse_failed(error),
    }
}

pub(super) async fn blob_body(repo: &ReadRepository, object: &str) -> Result<Option<Body>> {
    if !object_has_type(repo, object, b"blob\n").await? {
        return Ok(None);
    }
    let process = repo.spawn_read(&["cat-file", "blob", object]).await?;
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
    if matches!(
        error.downcast_ref::<CompareError>(),
        Some(CompareError::TooLarge)
    ) {
        return api_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "repository listing exceeds the response limit",
        );
    }
    eprintln!("could not read repository: {error:#}");
    api_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "could not read repository",
    )
}
