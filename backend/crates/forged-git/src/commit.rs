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
