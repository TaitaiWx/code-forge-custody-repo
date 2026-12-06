use std::path::Path;

use anyhow::{Context, Result as AnyResult, ensure};
use axum::{
    http::{HeaderMap, Method},
    response::Response,
};
use sha2::{Digest, Sha256};
use tokio::{fs::File, io::AsyncReadExt};

use super::{Error, RepositoryState};

pub(super) const MANIFEST_LIMIT: u64 = 4 << 20;
pub(super) const BINARY_CONTENT: &str = "application/octet-stream";

pub(super) fn sha256(digest: &str) -> Option<&str> {
    let hash = digest.strip_prefix("sha256:")?;
    (hash.len() == 64
        && hash
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
    .then_some(hash)
}

pub(super) async fn open(
    state: &RepositoryState,
    digest: &str,
) -> Result<Option<(File, u64)>, Error> {
    let key = key(digest).ok_or(Error::Invalid)?;
    Ok(
        crate::object_storage::open_local(&state.data_dir.join("registry"), &key)
            .await
            .context("open registry blob")?,
    )
}

pub(super) fn key(digest: &str) -> Option<String> {
    let hash = sha256(digest)?;
    Some(format!("blobs/sha256/{}/{hash}", &hash[..2]))
}

pub(super) async fn manifest(
    state: &RepositoryState,
    digest: &str,
) -> Result<Option<Vec<u8>>, Error> {
    Ok(manifest_on_volume(&state.data_dir.join("registry"), digest).await?)
}

pub(super) async fn manifest_on_volume(root: &Path, digest: &str) -> AnyResult<Option<Vec<u8>>> {
    let key = key(digest).context("invalid registry manifest digest")?;
    let Some((file, len)) = crate::object_storage::open_local(root, &key).await? else {
        return Ok(None);
    };
    ensure!(
        len <= MANIFEST_LIMIT,
        "registry manifest exceeds size limit"
    );
    let mut body = Vec::with_capacity(len as usize);
    file.take(MANIFEST_LIMIT + 1)
        .read_to_end(&mut body)
        .await
        .context("read registry manifest")?;
    ensure!(
        body.len() as u64 == len && matches_digest(digest, &body),
        "registry manifest checksum mismatch"
    );
    Ok(Some(body))
}

pub(super) fn matches_digest(digest: &str, bytes: &[u8]) -> bool {
    sha256(digest).is_some_and(|expected| hex::encode(Sha256::digest(bytes)) == expected)
}

pub(super) async fn download(
    state: &RepositoryState,
    digest: &str,
    size: Option<i64>,
    method: &Method,
    headers: &HeaderMap,
    content_type: &'static str,
) -> Result<Response, Error> {
    let (file, total) = open(state, digest).await?.ok_or(Error::Missing)?;
    if size.is_some_and(|size| u64::try_from(size) != Ok(total)) {
        return Err(Error::Unavailable);
    }
    Ok(crate::http::local_download::stream(file, total, method, headers, content_type).await?)
}
