use std::{fmt, fmt::Write, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use tokio::time::timeout;

use crate::{
    PublicationError, ReadRepository,
    journal::{valid_object_id, valid_ref_name, zero_oid},
    merge_candidate::{bounded_read, run_bounded},
};

const TAG_REFS: &str = "refs/tags/";
const REF_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_TAG_BYTES: u64 = 32 << 20;

#[derive(Serialize)]
pub struct Tag {
    pub name: String,
    pub commit: String,
    pub object_id: String,
    pub annotated: bool,
    pub message: String,
}

#[derive(Debug)]
pub enum TagError {
    InvalidName,
    InvalidObjectId,
    NotFound,
    RefChanged,
}

impl fmt::Display for TagError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(match self {
            Self::InvalidName => "invalid tag name",
            Self::InvalidObjectId => "invalid tag object ID",
            Self::NotFound => "tag or target commit not found",
            Self::RefChanged => "tag already exists or points to a different object",
        })
    }
}

impl std::error::Error for TagError {}

pub fn valid_tag_name(name: &str) -> bool {
    !name.starts_with('-')
        && !name.split('/').any(|component| component == "@")
        && valid_ref_name(&format!("{TAG_REFS}{name}"))
}

impl ReadRepository {
    pub async fn list_tags(&self) -> Result<Vec<Tag>> {
        let (status, output) = bounded_read(
            self,
            &[
                "for-each-ref",
                "--sort=-refname",
                "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)",
                TAG_REFS,
            ],
            MAX_TAG_BYTES,
        )
        .await?;
        ensure!(status.success(), "could not enumerate Git tags");
        let mut tags = decode_tag_refs(&output)?;
        let mut objects = String::new();
        let mut revisions = String::new();
        for tag in tags.iter().filter(|tag| tag.annotated) {
            writeln!(objects, "{}", tag.object_id)?;
            writeln!(revisions, "{}^{{commit}}", tag.object_id)?;
        }
        if objects.is_empty() {
            return Ok(tags);
        }

        let raw = self.spawn_read_with_input(&["cat-file", "--batch"])?;
        let commits = self.spawn_read_with_input(&["cat-file", "--batch-check=%(objectname)"])?;
        let ((raw_status, raw), (commit_status, commits)) = tokio::try_join!(
            run_bounded(raw, MAX_TAG_BYTES, Some(objects.as_bytes())),
            run_bounded(commits, MAX_TAG_BYTES, Some(revisions.as_bytes())),
        )?;
        ensure!(
            raw_status.success() && commit_status.success(),
            "could not read Git tag objects"
        );
        decode_tag_objects(&mut tags, &raw, &commits)?;
        Ok(tags)
    }

    /// Pin the target commit before the caller applies tag write policy.
    pub async fn resolve_tag_target(&self, target: &str) -> Result<String> {
        timeout(REF_TIMEOUT, self.tag_target_commit(target))
            .await
            .context("resolve tag target timed out")??
            .ok_or_else(|| TagError::NotFound.into())
    }

    async fn tag_target_commit(&self, target: &str) -> Result<Option<String>> {
        if target.is_empty() || target == "HEAD" {
            return self.resolve_candidate("HEAD").await;
        }
        if valid_object_id(target) {
            return self.resolve_candidate(target).await;
        }
        if ["refs/heads/", TAG_REFS, "refs/forks/"]
            .iter()
            .any(|prefix| target.starts_with(prefix))
        {
            if !valid_ref_name(target) {
                return Ok(None);
            }
            return match self.ref_object_id(target).await? {
                Some(object) => self.resolve_candidate(&object).await,
                None => Ok(None),
            };
        }
        for prefix in ["refs/heads/", TAG_REFS] {
            let reference = format!("{prefix}{target}");
            if valid_ref_name(&reference) {
                if let Some(object) = self.ref_object_id(&reference).await? {
                    return self.resolve_candidate(&object).await;
                }
            }
        }
        if (4..64).contains(&target.len()) && target.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return self.resolve_candidate(target).await;
        }
        Ok(None)
    }

    /// Create a lightweight tag at a pinned commit, comparing the literal ref
    /// with absence while holding the caller's write authorization fence.
    pub async fn create_tag(
        &self,
        executable: &Path,
        pusher: &str,
        name: &str,
        commit: &str,
    ) -> Result<Tag> {
        let reference = tag_ref(name)?;
        if !valid_object_id(commit) || zero_oid(commit) {
            return Err(TagError::NotFound.into());
        }
        let resolved = self.resolve_tag_target(commit).await?;
        if !resolved.eq_ignore_ascii_case(commit) {
            return Err(TagError::NotFound.into());
        }
        if self.read_tag_ref(&reference).await? != TagRef::Missing {
            return Err(TagError::RefChanged.into());
        }
        let zero = "0".repeat(resolved.len());
        self.publish_single_ref(executable, pusher, &reference, &zero, &resolved)
            .await
            .map_err(tag_publication_error)?;
        Ok(Tag {
            name: name.into(),
            commit: resolved.clone(),
            object_id: resolved,
            annotated: false,
            message: String::new(),
        })
    }

    /// Delete the literal tag only if its raw object ID still matches.
    pub async fn delete_tag(
        &self,
        executable: &Path,
        pusher: &str,
        name: &str,
        expected: &str,
    ) -> Result<()> {
        let reference = tag_ref(name)?;
        if !valid_object_id(expected) || zero_oid(expected) {
            return Err(TagError::InvalidObjectId.into());
        }
        let TagRef::Object(current) = self.read_tag_ref(&reference).await? else {
            return Err(TagError::NotFound.into());
        };
        if current != expected {
            return Err(TagError::RefChanged.into());
        }
        let zero = "0".repeat(expected.len());
        self.publish_single_ref(executable, pusher, &reference, expected, &zero)
            .await
            .map_err(tag_publication_error)
    }

    async fn read_tag_ref(&self, reference: &str) -> Result<TagRef> {
        timeout(REF_TIMEOUT, async {
            let (status, _) = self
                .read_output(&["symbolic-ref", "--quiet", reference])
                .await?;
            match status.code() {
                Some(0) => Ok(TagRef::Symbolic),
                Some(1) => Ok(self
                    .ref_object_id(reference)
                    .await?
                    .map_or(TagRef::Missing, TagRef::Object)),
                _ => anyhow::bail!("could not inspect Git tag reference"),
            }
        })
        .await
        .context("read tag reference timed out")?
    }
}

#[derive(PartialEq, Eq)]
enum TagRef {
    Missing,
    Symbolic,
    Object(String),
}

fn tag_ref(name: &str) -> Result<String> {
    if !valid_tag_name(name) {
        return Err(TagError::InvalidName.into());
    }
    Ok(format!("{TAG_REFS}{name}"))
}

fn tag_publication_error(error: anyhow::Error) -> anyhow::Error {
    if matches!(
        error.downcast_ref::<PublicationError>(),
        Some(PublicationError::RefChanged)
    ) {
        return TagError::RefChanged.into();
    }
    error
}

fn decode_tag_refs(output: &[u8]) -> Result<Vec<Tag>> {
    output
        .split_inclusive(|&byte| byte == b'\n')
        .map(|line| {
            let line = line
                .strip_suffix(b"\n")
                .context("incomplete Git tag reference")?;
            let mut fields = line.split(|&byte| byte == 0);
            let name = fields
                .next()
                .and_then(|name| name.strip_prefix(TAG_REFS.as_bytes()))
                .filter(|name| !name.is_empty())
                .context("invalid Git tag reference name")?;
            let oid = std::str::from_utf8(fields.next().context("missing Git tag object ID")?)?;
            let kind = fields.next().context("missing Git tag object type")?;
            let symbolic = !fields
                .next()
                .context("missing Git tag ref type")?
                .is_empty();
            ensure!(
                valid_object_id(oid) && fields.next().is_none(),
                "invalid Git tag reference fields"
            );
            let annotated = kind == b"tag" && !symbolic;
            let object_id = if symbolic {
                "0".repeat(oid.len())
            } else {
                oid.into()
            };
            Ok(Tag {
                name: String::from_utf8_lossy(name).into_owned(),
                commit: if annotated {
                    String::new()
                } else {
                    object_id.clone()
                },
                object_id,
                annotated,
                message: String::new(),
            })
        })
        .collect()
}

fn decode_tag_objects(tags: &mut [Tag], mut raw: &[u8], commits: &[u8]) -> Result<()> {
    let mut commits = std::str::from_utf8(commits)?.split_terminator('\n');
    for tag in tags.iter_mut().filter(|tag| tag.annotated) {
        let header_end = raw
            .iter()
            .position(|&byte| byte == b'\n')
            .context("missing Git tag object header")?;
        let mut header = std::str::from_utf8(&raw[..header_end])?.split(' ');
        ensure!(
            header.next() == Some(tag.object_id.as_str()) && header.next() == Some("tag"),
            "invalid Git tag object header"
        );
        let size: usize = header
            .next()
            .context("missing Git tag object size")?
            .parse()?;
        let (object, rest) = raw[header_end + 1..]
            .split_at_checked(size)
            .context("incomplete Git tag object")?;
        raw = rest
            .strip_prefix(b"\n")
            .context("missing Git tag object terminator")?;
        tag.message = tag_message(object);
        let commit = commits.next().context("missing Git tag commit result")?;
        if valid_object_id(commit) {
            tag.commit = commit.into();
        } else {
            ensure!(
                commit.strip_suffix("^{commit} missing") == Some(tag.object_id.as_str()),
                "invalid Git tag commit result"
            );
        }
    }
    ensure!(
        raw.is_empty() && commits.next().is_none(),
        "extra Git tag data"
    );
    Ok(())
}

fn tag_message(object: &[u8]) -> String {
    let Some(header_end) = object.windows(2).position(|pair| pair == b"\n\n") else {
        return String::new();
    };
    let message = &object[header_end + 2..];
    let mut offset = 0;
    let mut end = message.len();
    for line in message.split_inclusive(|&byte| byte == b'\n') {
        if [
            "-----BEGIN PGP SIGNATURE-----",
            "-----BEGIN PGP MESSAGE-----",
            "-----BEGIN CERTIFICATE-----",
            "-----BEGIN SIGNED MESSAGE-----",
            "-----BEGIN SSH SIGNATURE-----",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix.as_bytes()))
        {
            end = offset;
        }
        offset += line.len();
    }
    String::from_utf8_lossy(&message[..end]).into_owned()
}
