use anyhow::{Context, Result, ensure};

use crate::{Pool, Store};

impl Store {
    pub async fn protected_ci_branch(&self, repo_id: i64, branch: &str) -> Result<bool> {
        self.require_write_access()?;
        Ok(self
            .match_branch_protection(repo_id, branch)
            .await?
            .is_some_and(|rule| {
                rule.require_pr
                    && rule.block_force_push
                    && rule.block_deletion
                    && rule.requires_approvals
            }))
    }

    pub async fn encrypted_ci_secrets(&self, repo_id: i64) -> Result<Vec<(String, String)>> {
        self.require_write_access()?;
        // Encrypted values are stored as base64. Don't transfer oversized
        // secret sets into the process before applying the Runner's body cap.
        let sql = "SELECT s.name, CASE WHEN SUM(length(s.name) + length(s.encrypted)) OVER () <= $2
                                     THEN s.encrypted END FROM ci_secrets s
            JOIN repos r ON r.id = s.repo_id AND r.deleted_at = '' WHERE s.repo_id = $1 LIMIT 4097";
        let max_encoded = 6_i64 * 1024 * 1024;
        let values: Vec<(String, Option<String>)> = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sql)
                    .bind(repo_id)
                    .bind(max_encoded)
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sql)
                    .bind(repo_id)
                    .bind(max_encoded)
                    .fetch_all(pool)
                    .await
            }
        }
        .context("load repository CI secrets")?;
        ensure!(
            values.len() <= 4096,
            "repository CI secret set exceeds Runner limits"
        );
        values
            .into_iter()
            .map(|(name, value)| {
                Ok((
                    name,
                    value.context("repository CI secret set exceeds Runner limits")?,
                ))
            })
            .collect()
    }
}
