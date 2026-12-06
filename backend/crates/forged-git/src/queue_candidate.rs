use std::time::Duration;

use anyhow::{Context, Result, ensure};
use tokio::{io::AsyncReadExt, time::timeout};

use crate::{
    ReadRepository,
    journal::{valid_object_id, zero_oid},
    ref_publication::PublicationError,
};

const REF_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_COMMIT_BYTES: u64 = 1024 * 1024;

impl ReadRepository {
    /// Pin the admitted commit under the same internal ref Go workers use.
    /// The caller holds the shared repository queue lock.
    pub async fn pin_merge_queue_candidate(&self, entry_id: i64, oid: &str) -> Result<()> {
        self.require_live_objects()?;
        ensure!(
            valid_object_id(oid) && !zero_oid(oid),
            "invalid merge queue candidate"
        );
        let reference = merge_queue_candidate_ref(entry_id)?;
        let commit = timeout(REF_TIMEOUT, self.resolve_commit(oid))
            .await
            .context("resolve merge queue candidate timed out")??;
        ensure!(
            commit.as_deref() == Some(oid),
            "candidate commit is unavailable"
        );
        let previous = self.queue_candidate_oid(&reference).await?;
        if previous.as_deref() == Some(oid) {
            return Ok(());
        }
        let empty = "0".repeat(oid.len());
        self.update_candidate_ref(&[
            "update-ref",
            "--no-deref",
            &reference,
            oid,
            previous.as_deref().unwrap_or(&empty),
        ])
        .await
    }

    /// Remove the terminal candidate reference without following symbolic refs.
    pub async fn drop_merge_queue_candidate(&self, entry_id: i64) -> Result<()> {
        self.require_live_objects()?;
        let reference = merge_queue_candidate_ref(entry_id)?;
        if let Some(oid) = self.queue_candidate_oid(&reference).await? {
            self.update_candidate_ref(&["update-ref", "--no-deref", "-d", &reference, &oid])
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn queue_candidate_oid(&self, reference: &str) -> Result<Option<String>> {
        timeout(REF_TIMEOUT, self.direct_ref_object_id(reference))
            .await
            .context("read merge queue candidate ref timed out")?
    }

    async fn update_candidate_ref(&self, args: &[&str]) -> Result<()> {
        let mut command = self.spawn_read(args)?;
        let status = timeout(REF_TIMEOUT, command.wait()).await;
        if !matches!(status, Ok(Ok(_))) {
            let _ = command.terminate_and_wait().await;
        }
        if !status
            .context("update merge queue candidate ref timed out")??
            .success()
        {
            return Err(PublicationError::RefChanged.into());
        }
        Ok(())
    }

    pub(crate) async fn verify_merge_queue_parents(
        &self,
        before: &str,
        head: &str,
        oid: &str,
    ) -> Result<()> {
        ensure!(
            before != head,
            "merge queue candidate requires distinct parents"
        );
        let mut command = self.spawn_read(&["cat-file", "commit", oid])?;
        let status = timeout(REF_TIMEOUT, async {
            let output = command
                .take_stdout()
                .context("merge queue commit output unavailable")?;
            let mut bytes = Vec::new();
            output
                .take(MAX_COMMIT_BYTES + 1)
                .read_to_end(&mut bytes)
                .await?;
            ensure!(
                bytes.len() as u64 <= MAX_COMMIT_BYTES,
                "merge queue commit exceeds its size limit"
            );
            ensure!(
                command.wait().await?.success(),
                "cannot read merge queue candidate commit"
            );
            let mut lines = bytes.split(|byte| *byte == b'\n');
            ensure!(
                lines.next().is_some_and(|line| line.starts_with(b"tree ")),
                "invalid merge queue commit header"
            );
            ensure!(
                lines.next().and_then(|line| line.strip_prefix(b"parent "))
                    == Some(before.as_bytes())
                    && lines.next().and_then(|line| line.strip_prefix(b"parent "))
                        == Some(head.as_bytes())
                    && lines
                        .next()
                        .is_some_and(|line| line.starts_with(b"author ")),
                "merge queue candidate does not have the expected parents"
            );
            Ok::<_, anyhow::Error>(())
        })
        .await;
        if !matches!(&status, Ok(Ok(()))) {
            let _ = command.terminate_and_wait().await;
        }
        status.context("read merge queue candidate parents timed out")?
    }
}

pub(crate) fn merge_queue_candidate_ref(entry_id: i64) -> Result<String> {
    ensure!(entry_id > 0, "invalid merge queue entry identity");
    Ok(format!("refs/forged/merge-queue/{entry_id}"))
}
