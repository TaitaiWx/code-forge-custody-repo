use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde_json::json;

use crate::{
    BranchWriteReservation, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    push_effects::push_event_key,
    repository_branch_write::initial_default_is_governed,
};

pub struct InitialBranchEffect<'a> {
    pub event: &'a str,
    pub repo: i64,
    pub previous_default: &'a str,
    pub branch: &'a str,
    pub sha: &'a str,
    pub filename: &'a str,
    pub actor: Option<i64>,
    pub at: DateTime<Utc>,
}

impl InitialBranchEffect<'_> {
    fn key(&self) -> String {
        push_event_key(self.event, self.branch, "repo.init")
    }
}

impl Store {
    /// Lock the repository before deciding whether replay can repair its default branch.
    /// The caller holds the repository queue and organization approval locks.
    pub async fn reserve_initialization_recovery(
        &self,
        effect: &InitialBranchEffect<'_>,
        branch_exists: bool,
    ) -> Result<Option<(BranchWriteReservation, bool)>> {
        let mut tx = self.begin_storage_transaction().await?;
        tx.lock_repository_change(effect.repo)
            .await
            .map_err(|error| anyhow::anyhow!("lock initializing repository: {error:?}"))?;
        let recorded: bool = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM activity_log WHERE push_event_key = $1)"
            )
            .bind(effect.key()),
            fetch_one
        )
        .context("check initial branch receipt")?;
        if recorded {
            return Ok(None);
        }
        let current: String = storage_query!(
            &mut tx,
            sqlx::query_scalar("SELECT default_branch FROM repos WHERE id = $1").bind(effect.repo),
            fetch_one
        )
        .context("read the current default branch")?;
        let apply_default = branch_exists
            && current == effect.previous_default
            && (current == effect.branch
                || !initial_default_is_governed(&mut tx, effect.repo).await?);
        Ok(Some((BranchWriteReservation(tx), apply_default)))
    }
}

impl BranchWriteReservation {
    /// The activity receipt and default-branch update commit together.
    pub async fn finish_initialization(
        mut self,
        effect: InitialBranchEffect<'_>,
        apply_default: bool,
    ) -> Result<()> {
        let payload = json!({"branch": effect.branch, "sha": effect.sha, "file": effect.filename});
        let inserted: Option<i64> = storage_query!(
            &mut self.0,
            sqlx::query_scalar(
                "INSERT INTO activity_log (repo_id, actor_id, kind, payload, created_at, push_event_key)
                 VALUES ($1, $2, 'repo.init', $3, $4, $5)
                 ON CONFLICT(push_event_key) DO NOTHING RETURNING id"
            )
            .bind(effect.repo)
            .bind(effect.actor)
            .bind(payload.to_string())
            .bind(effect.at.format("%Y-%m-%dT%H:%M:%S%.9fZ").to_string())
            .bind(effect.key()),
            fetch_optional
        ).context("record repository initialization")?;
        if inserted.is_some() && apply_default && effect.previous_default != effect.branch {
            storage_query!(
                &mut self.0,
                sqlx::query(
                    "UPDATE repos SET default_branch = $3, updated_at = $4
                     WHERE id = $1 AND default_branch = $2 AND deleted_at = ''"
                )
                .bind(effect.repo)
                .bind(effect.previous_default)
                .bind(effect.branch)
                .bind(now()),
                execute
            )
            .context("set the initialized default branch")?;
        }
        self.finish().await
    }
}
