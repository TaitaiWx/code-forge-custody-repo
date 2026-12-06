use std::{path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use tokio::{sync::Semaphore, time::timeout};

use crate::{
    FileChangeError, PreparedMergeCandidate, PublicationError, ReadRepository, ReceiveUpdate,
    RecordedInitialization,
    compare::valid_branch_name,
    file_tree::{
        MAX_MESSAGE_BYTES, file_path_within_limits, valid_file_path, write_object, written_oid,
    },
    journal::{new_event, valid_object_id, zero_oid},
    merge_candidate::{bounded_read, identity_field, new_scratch, stage_candidate},
};

const REF_DEADLINE: Duration = Duration::from_secs(5);
const PREPARE_DEADLINE: Duration = Duration::from_secs(30);
const MAX_FILES: usize = 32;
const MAX_SEED_BYTES: usize = 25 << 20;
static SEED_COMMITS: Semaphore = Semaphore::const_new(2);

impl ReadRepository {
    /// An existing tag does not count as an initialized service branch.
    pub async fn has_no_branches(&self) -> Result<bool> {
        let (status, output) = timeout(
            REF_DEADLINE,
            bounded_read(
                self,
                &[
                    "for-each-ref",
                    "--count=1",
                    "--format=%(refname)",
                    "refs/heads/",
                ],
                4096,
            ),
        )
        .await
        .context("checking repository branches timed out")??;
        ensure!(status.success(), "could not list repository branches");
        Ok(output.is_empty())
    }

    pub async fn prepare_initial_commit(
        &self,
        files: &[(&str, &str)],
        author_name: &str,
        author_email: &str,
        message: &str,
    ) -> Result<PreparedMergeCandidate> {
        self.require_live_objects()?;
        if files.is_empty() || files.iter().any(|(path, _)| !valid_file_path(path)) {
            return Err(FileChangeError::InvalidPath.into());
        }
        if message.contains('\0') {
            return Err(FileChangeError::InvalidMessage.into());
        }
        if files.len() > MAX_FILES
            || files.iter().any(|(path, _)| !file_path_within_limits(path))
            || files
                .iter()
                .try_fold(0_usize, |size, (_, text)| size.checked_add(text.len()))
                .is_none_or(|size| size > MAX_SEED_BYTES)
            || message.len() > MAX_MESSAGE_BYTES
        {
            return Err(FileChangeError::Limit.into());
        }
        let permit = SEED_COMMITS
            .try_acquire()
            .map_err(|_| FileChangeError::Busy)?;
        timeout(PREPARE_DEADLINE, async {
            let (status, format) = self
                .read_output(&["rev-parse", "--show-object-format"])
                .await?;
            ensure!(status.success(), "could not read repository object format");
            let oid_len = match std::str::from_utf8(&format)?.trim_end() {
                "sha1" => 40,
                "sha256" => 64,
                _ => anyhow::bail!("unknown repository object format"),
            };
            let author = identity_field(author_name, "forged");
            let email = identity_field(author_email, "forged@localhost");
            let (scratch, quarantine) = new_scratch(self, oid_len, author, email).await?;
            let zero = "0".repeat(oid_len);
            let mut index = Vec::new();
            for (path, content) in files {
                let oid = write_object(self, &scratch, &zero, "blob", content.as_bytes()).await?;
                index.extend_from_slice(format!("100644 {oid}\t{path}\0").as_bytes());
            }
            let (status, _) = scratch
                .run(
                    self,
                    &["update-index", "--add", "-z", "--index-info"],
                    Some(&index),
                )
                .await?;
            ensure!(status.success(), "could not stage initial commit files");
            let (status, tree) = scratch.run(self, &["write-tree"], None).await?;
            ensure!(status.success(), "could not write the initial commit tree");
            let tree = written_oid(&tree, oid_len)?;
            let (status, commit) = scratch
                .run(
                    self,
                    &["commit-tree", &tree, "--no-gpg-sign"],
                    Some(message.as_bytes()),
                )
                .await?;
            ensure!(status.success(), "could not write the initial commit");
            let oid = written_oid(&commit, oid_len)?;
            stage_candidate(self, &scratch, quarantine, oid, &[], permit).await
        })
        .await
        .context("initial commit preparation timed out")?
    }

    /// Publish after admission, with the exclusive repository queue lock held.
    pub async fn publish_initial_branch(
        &self,
        executable: &Path,
        pusher: &str,
        branch: &str,
        revision: &str,
        advertised_default: bool,
    ) -> Result<()> {
        self.require_live_objects()?;
        ensure!(valid_branch_name(branch), "invalid initial branch");
        ensure!(
            valid_object_id(revision) && !zero_oid(revision),
            "invalid initial commit"
        );
        if !self.has_no_branches().await? {
            return Err(PublicationError::RefChanged.into());
        }
        let reference = format!("refs/heads/{branch}");
        let zero = "0".repeat(revision.len());
        self.publish_single_ref(executable, pusher, &reference, &zero, revision)
            .await?;
        if !advertised_default {
            self.advertise_initialized_branch(branch).await?;
        }
        Ok(())
    }

    /// Record the initial branch and the old default in the same journal entry.
    /// The caller holds the exclusive repository queue lock.
    pub async fn publish_repository_initialization(
        &self,
        executable: &Path,
        pusher: &str,
        branch: &str,
        revision: &str,
        initialization: RecordedInitialization,
    ) -> Result<crate::ReceivedPush> {
        self.require_live_objects()?;
        ensure!(valid_branch_name(branch), "invalid initial branch");
        ensure!(
            valid_object_id(revision) && !zero_oid(revision),
            "invalid initial commit"
        );
        if !self.has_no_branches().await? {
            return Err(PublicationError::RefChanged.into());
        }
        let mut event = new_event(
            self.id,
            pusher,
            vec![ReceiveUpdate {
                name: format!("refs/heads/{branch}"),
                before: "0".repeat(revision.len()),
                after: revision.to_owned(),
                verify_ref: String::new(),
                verify_sha: String::new(),
            }],
        )?;
        event.initialization = Some(initialization);
        self.publish_event(executable, event, None, None).await
    }

    /// Set Git HEAD after the first branch is confirmed by its reference journal.
    pub async fn advertise_initialized_branch(&self, branch: &str) -> Result<()> {
        self.require_live_objects()?;
        ensure!(valid_branch_name(branch), "invalid initial branch");
        let reference = format!("refs/heads/{branch}");
        let (status, head) = timeout(
            REF_DEADLINE,
            self.read_output(&["symbolic-ref", "--quiet", "HEAD"]),
        )
        .await
        .context("reading the advertised default branch timed out")??;
        if status.success() && head.strip_suffix(b"\n") == Some(reference.as_bytes()) {
            return Ok(());
        }
        let (status, _) = timeout(
            REF_DEADLINE,
            self.read_output(&[
                "-c",
                "core.hooksPath=/dev/null",
                "symbolic-ref",
                "HEAD",
                &reference,
            ]),
        )
        .await
        .context("setting the advertised default branch timed out")??;
        ensure!(
            status.success(),
            "could not set the advertised default branch"
        );
        Ok(())
    }
}
