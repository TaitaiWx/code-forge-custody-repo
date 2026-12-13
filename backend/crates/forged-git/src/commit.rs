use crate::{
    CompareError, ReadRepository,
    compare::{MAX_COMMIT_BYTES, MAX_LOG_BYTES},
};
use std::collections::HashSet;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, SecondsFormat};
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Commit {
    hash: String,
    author: String,
    email: String,
    timestamp: String,
    subject: String,
    body: String,
}

impl Commit {
    pub fn decode(hash: String, object: &[u8]) -> Result<(Self, Vec<String>)> {
        let object = String::from_utf8_lossy(object);
        let (headers, message) = object.split_once("\n\n").unwrap_or((&object, ""));
        let mut headers = headers.split('\n');
        ensure!(
            headers
                .next()
                .and_then(|line| line.strip_prefix("tree "))
                .is_some_and(|id| valid_oid(id, hash.len())),
            "invalid commit tree"
        );

        let mut parents = Vec::new();
        let mut header = headers.next();
        while let Some(parent) = header.and_then(|line| line.strip_prefix("parent ")) {
            ensure!(valid_oid(parent, hash.len()), "invalid commit parent");
            parents.push(parent.to_ascii_lowercase());
            header = headers.next();
        }
        let (author, email, seconds) = header
            .and_then(|line| line.strip_prefix("author "))
            .and_then(decode_author)
            .unwrap_or(("", "", None));
        let commit = Self::from_metadata(hash, author.into(), email.into(), seconds, message)?;
        Ok((commit, parents))
    }

    pub(crate) fn from_metadata(
        hash: String,
        author: String,
        email: String,
        seconds: Option<i64>,
        message: &str,
    ) -> Result<Self> {
        let timestamp = match seconds {
            Some(seconds) => DateTime::from_timestamp(seconds, 0)
                .context("invalid author date")?
                .to_rfc3339_opts(SecondsFormat::Secs, true),
            None => "0001-01-01T00:00:00Z".to_owned(),
        };
        let message = message.trim_end_matches('\n');
        let (subject, body) = message.split_once("\n\n").unwrap_or((message, ""));
        Ok(Self {
            hash,
            author,
            email,
            timestamp,
            subject: subject.to_owned(),
            body: body.trim().to_owned(),
        })
    }
}

fn decode_author(author: &str) -> Option<(&str, &str, Option<i64>)> {
    let (identity, date) = author.rsplit_once('>')?;
    let (name, email) = identity.rsplit_once('<')?;
    let timestamp = date
        .strip_prefix(' ')
        .and_then(|date| date.split(' ').next())
        .and_then(|seconds| seconds.parse().ok());
    Some((name.trim_matches(' '), email, timestamp))
}

fn valid_oid(object: &str, length: usize) -> bool {
    object.len() == length && object.bytes().all(|byte| byte.is_ascii_hexdigit())
}

impl ReadRepository {
    pub async fn list_commits(&self, start: String, limit: usize) -> Result<Vec<Commit>> {
        let mut child =
            self.spawn_read_with_input(&["--no-replace-objects", "cat-file", "--batch"])?;
        let mut remaining = MAX_LOG_BYTES;
        let mut object = Vec::new();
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
            let size = fields
                .next()
                .context("missing commit object size")?
                .parse()?;
            reserve_commit_bytes(&mut remaining, size)?;
            object.resize(size, 0);
            output.read_exact(&mut object).await?;
            ensure!(
                output.read_u8().await? == b'\n',
                "incomplete Git commit object"
            );

            let (commit, parents) = Commit::decode(hash, &object)?;
            commits.push(commit);
            // Walk a merge's parents in commit order, descending the first
            // parent's history before visiting the remaining parents.
            pending.extend(parents.into_iter().rev());
        }
        drop(input);
        let status = child.wait().await?;
        ensure!(status.success(), "git cat-file failed: {status}");
        Ok(commits)
    }
}

fn reserve_commit_bytes(remaining: &mut usize, size: usize) -> Result<()> {
    if size > MAX_COMMIT_BYTES || size > *remaining {
        return Err(CompareError::TooLarge.into());
    }
    *remaining -= size;
    Ok(())
}

#[test]
fn bounds_commit_objects_and_combined_history_before_reading() {
    let mut remaining = MAX_LOG_BYTES;
    assert!(reserve_commit_bytes(&mut remaining, MAX_COMMIT_BYTES + 1).is_err());
    assert_eq!(remaining, MAX_LOG_BYTES);
    while remaining > 0 {
        let size = MAX_COMMIT_BYTES.min(remaining);
        reserve_commit_bytes(&mut remaining, size).unwrap();
    }
    assert!(reserve_commit_bytes(&mut remaining, 1).is_err());
}
