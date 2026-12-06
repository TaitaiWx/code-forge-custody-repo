use std::{fmt, time::Duration};

use anyhow::{Context, Result, ensure};
use tokio::time::timeout;

use crate::{
    MergeCandidateError, ReadRepository,
    file_tree::{file_path_within_limits, read_object, valid_file_path},
    journal::{valid_object_id, zero_oid},
    merge_candidate::bounded_read,
};

const READ_DEADLINE: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub struct UnusableBranchFile;

impl fmt::Display for UnusableBranchFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("branch file must be a regular file within the size limit")
    }
}

impl std::error::Error for UnusableBranchFile {}

impl ReadRepository {
    /// Read a literal file from one pinned revision, ignoring links and filters.
    pub async fn read_regular_file(
        &self,
        revision: &str,
        path: &str,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>> {
        ensure!(
            valid_object_id(revision) && !zero_oid(revision),
            "invalid Git revision"
        );
        ensure!(
            valid_file_path(path) && file_path_within_limits(path),
            "invalid Git file path"
        );
        timeout(READ_DEADLINE, async {
            let (status, listing) = bounded_read(
                self,
                &[
                    "--literal-pathspecs",
                    "ls-tree",
                    "--full-tree",
                    "-z",
                    revision,
                    "--",
                    path,
                ],
                path.len() as u64 + 128,
            )
            .await?;
            ensure!(status.success(), "could not read Git tree entry");
            if listing.is_empty() {
                return Ok(None);
            }
            let suffix = format!("\t{path}\0");
            let header = std::str::from_utf8(&listing)?
                .strip_suffix(&suffix)
                .context("unexpected Git tree entry")?;
            let mut fields = header.split_ascii_whitespace();
            let mode = fields.next().context("missing Git tree entry mode")?;
            let kind = fields.next().context("missing Git tree entry type")?;
            let oid = fields.next().context("missing Git tree entry object ID")?;
            ensure!(
                valid_object_id(oid) && fields.next().is_none(),
                "invalid Git tree entry"
            );
            if kind != "blob" || !matches!(mode, "100644" | "100664" | "100755") {
                return Err(UnusableBranchFile.into());
            }
            match read_object(self, "blob", oid, max_bytes).await {
                Ok(Some(bytes)) => Ok(Some(bytes)),
                Ok(None) => anyhow::bail!("Git blob unavailable"),
                Err(error) if error.is::<MergeCandidateError>() => Err(UnusableBranchFile.into()),
                Err(error) => Err(error),
            }
        })
        .await
        .context("reading the Git branch file timed out")?
    }
}
