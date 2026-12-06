use anyhow::{Context, Result, ensure};
use chrono::{DateTime, SecondsFormat};
use serde::Serialize;
use tokio::time::timeout;

use crate::{
    Commit, CompareError, ReadRepository,
    compare::{COMMIT_LOG_FORMAT, COMPARE_SLOTS, COMPARE_TIMEOUT, MAX_LOG_BYTES, decode_commits},
    file_tree::{file_path_within_limits, valid_file_path},
    journal::valid_object_id,
};

const MAX_BLAME_BYTES: usize = 16 * 1024 * 1024;

#[derive(Serialize)]
pub struct BlameLine {
    line: usize,
    hash: String,
    author: String,
    timestamp: String,
    text: String,
}

impl ReadRepository {
    pub async fn file_history(&self, reference: &str, path: &str) -> Result<Vec<Commit>> {
        let _slot = COMPARE_SLOTS
            .try_acquire()
            .map_err(|_| CompareError::Busy)?;
        timeout(COMPARE_TIMEOUT, async {
            let path = validate_path(path)?;
            let hash = self
                .resolve_compare_ref(reference)
                .await?
                .ok_or(CompareError::RefNotFound)?;
            let (status, bytes) = self
                .compare_output(
                    &[
                        "--literal-pathspecs",
                        "log",
                        "--no-show-signature",
                        "--encoding=UTF-8",
                        "--full-history",
                        "--max-count=100",
                        "-z",
                        COMMIT_LOG_FORMAT,
                        &hash,
                        "--",
                        path,
                    ],
                    MAX_LOG_BYTES,
                )
                .await?;
            ensure!(status.success(), "could not read file history");
            decode_commits(&bytes, hash.len())
        })
        .await
        .map_err(|_| CompareError::TimedOut)?
    }

    pub async fn blame_path(&self, reference: &str, path: &str) -> Result<Vec<BlameLine>> {
        let _slot = COMPARE_SLOTS
            .try_acquire()
            .map_err(|_| CompareError::Busy)?;
        timeout(COMPARE_TIMEOUT, async {
            let path = validate_path(path)?;
            let hash = self
                .resolve_compare_ref(reference)
                .await?
                .ok_or(CompareError::RefNotFound)?;
            let (status, output) = self
                .compare_output(
                    &[
                        "--literal-pathspecs",
                        "blame",
                        "--ignore-revs-file",
                        "",
                        "--line-porcelain",
                        "--no-textconv",
                        "--root",
                        "--encoding=UTF-8",
                        &hash,
                        "--",
                        path,
                    ],
                    MAX_BLAME_BYTES,
                )
                .await?;
            if !status.success() {
                return Err(CompareError::RefNotFound.into());
            }
            decode_blame(&output, hash.len())
        })
        .await
        .map_err(|_| CompareError::TimedOut)?
    }
}

fn validate_path(path: &str) -> Result<&str> {
    let path = path.trim_start_matches('/');
    if !valid_file_path(path) || !file_path_within_limits(path) {
        return Err(CompareError::InvalidRef.into());
    }
    Ok(path)
}

fn decode_blame(output: &[u8], oid_length: usize) -> Result<Vec<BlameLine>> {
    let mut lines = output.split_inclusive(|byte| *byte == b'\n');
    let mut result = Vec::new();
    while let Some(header) = lines.next() {
        let mut columns = std::str::from_utf8(header)?.split_ascii_whitespace();
        let hash = columns.next().context("missing Git blame object ID")?;
        ensure!(
            hash.len() == oid_length && valid_object_id(hash),
            "invalid Git blame object ID"
        );
        let line = columns
            .nth(1)
            .context("missing Git blame line number")?
            .parse()?;
        ensure!(line == result.len() + 1, "unexpected Git blame line number");
        let mut author = None;
        let mut date = None;
        let mut text = None;
        for entry in lines.by_ref() {
            let entry = entry
                .strip_suffix(b"\n")
                .context("incomplete Git blame output")?;
            if let Some(value) = entry.strip_prefix(b"\t") {
                text = Some(String::from_utf8_lossy(value).into_owned());
                break;
            }
            if let Some(value) = entry.strip_prefix(b"author ") {
                author = Some(String::from_utf8_lossy(value).into_owned());
            } else if let Some(value) = entry.strip_prefix(b"author-time ") {
                let seconds = std::str::from_utf8(value)?.parse()?;
                date = DateTime::from_timestamp(seconds, 0);
            }
        }
        result.push(BlameLine {
            line,
            hash: hash.to_owned(),
            author: author.context("missing Git blame author")?,
            timestamp: date
                .context("missing or invalid Git blame date")?
                .to_rfc3339_opts(SecondsFormat::Secs, true),
            text: text.context("missing Git blame line content")?,
        });
    }
    Ok(result)
}
