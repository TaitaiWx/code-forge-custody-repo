use anyhow::Context;
use jiff::{Span, Timestamp, civil::Date};
use serde::{Deserialize, Serialize};

use super::{
    OrganizationResourceError, OrganizationResourceRead, OrganizationUsageHistory,
    lock_resource_admin,
    usage::{day_millis, load_usage_history},
};
use crate::{
    AccountCredential, CiRequestContext, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

#[derive(Deserialize, Serialize)]
pub struct OrganizationUsageStatement {
    pub format_version: u16,
    pub month: String,
    pub period_closed: bool,
    pub storage_sample_days: usize,
    pub ci_covered_days: usize,
    pub storage_byte_days: String,
    pub ci_local_run_ms: String,
    pub ci_runner_run_ms: String,
    pub open_ci_attempts: i64,
    pub finalized_at: Option<String>,
    pub report: OrganizationUsageHistory,
}

impl OrganizationResourceRead {
    pub async fn monthly_usage(
        mut self,
        from: Date,
    ) -> Result<OrganizationUsageStatement, OrganizationResourceError> {
        if !self.is_root {
            return Err(OrganizationResourceError::NotFound);
        }
        let month = month_start(from)?;
        let statement = match load_statement(&mut self.tx, self.org_id, &month).await? {
            Some(saved) => saved,
            None => preview(&mut self.tx, self.org_id, from, month).await?,
        };
        self.tx.commit().await?;
        Ok(statement)
    }
}

impl Store {
    pub async fn finalize_monthly_usage(
        &self,
        org_id: i64,
        from: Date,
        credential: AccountCredential<'_>,
        request: &CiRequestContext<'_>,
    ) -> Result<OrganizationUsageStatement, OrganizationResourceError> {
        let month = month_start(from)?;
        let mut tx = self.begin_storage_transaction().await?;
        let admin = lock_resource_admin(&mut tx, org_id, credential, request).await?;
        if let Some(saved) = load_statement(&mut tx, org_id, &month).await? {
            tx.commit().await?;
            return Ok(saved);
        }
        // A claim can have a pre-boundary timestamp while its attempt is still
        // uncommitted. Wait for that workspace's claim before reading usage.
        let lock = tx.locking_sql("", " FOR SHARE");
        let sql =
            format!("SELECT workspace_id FROM ci_workspace_dispatch WHERE workspace_id = $1{lock}");
        let _: Option<String> = storage_query!(
            &mut tx,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(format!("org:{org_id}")),
            fetch_optional
        )?;
        let mut statement = preview(&mut tx, org_id, from, month).await?;
        if !statement.period_closed
            || statement.open_ci_attempts != 0
            || statement.ci_covered_days == 0
        {
            return Err(OrganizationResourceError::StatementUnavailable);
        }
        statement.finalized_at = Some(now());
        let snapshot =
            serde_json::to_string(&statement).context("encode organization usage statement")?;
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO organization_usage_statements (org_id, month, statement)
                 VALUES ($1, $2, $3)"
            )
            .bind(org_id)
            .bind(&statement.month)
            .bind(snapshot),
            execute
        )
        .context("persist organization usage statement")?;
        admin
            .audit(
                &mut tx,
                request,
                "org.usage.month.finalize",
                serde_json::json!({
                    "month": statement.month,
                    "storage_sample_days": statement.storage_sample_days,
                    "ci_covered_days": statement.ci_covered_days,
                }),
            )
            .await?;
        tx.commit().await?;
        Ok(statement)
    }
}

fn month_start(from: Date) -> Result<String, OrganizationResourceError> {
    if from.day() != 1
        || !(1..=9998).contains(&from.year())
        || from > jiff::tz::Offset::UTC.to_datetime(Timestamp::now()).date()
    {
        return Err(OrganizationResourceError::InvalidRange);
    }
    Ok(from.strftime("%Y-%m").to_string())
}

async fn load_statement(
    tx: &mut UploadTransaction,
    org_id: i64,
    month: &str,
) -> Result<Option<OrganizationUsageStatement>, OrganizationResourceError> {
    let snapshot: Option<String> = storage_query!(
        tx,
        sqlx::query_scalar(
            "SELECT statement FROM organization_usage_statements WHERE org_id = $1 AND month = $2"
        )
        .bind(org_id)
        .bind(month),
        fetch_optional
    )?;
    Ok(snapshot
        .map(|snapshot| serde_json::from_str(&snapshot))
        .transpose()
        .context("decode organization usage statement")?)
}

async fn preview(
    tx: &mut UploadTransaction,
    org_id: i64,
    from: Date,
    month: String,
) -> Result<OrganizationUsageStatement, OrganizationResourceError> {
    let end = from
        .checked_add(Span::new().months(1))
        .map_err(|_| OrganizationResourceError::InvalidRange)?;
    let today = jiff::tz::Offset::UTC.to_datetime(Timestamp::now()).date();
    let until = end.min(today + Span::new().days(1));
    // Check before reading usage. Finalization holds the dispatch lock above,
    // so its closed period cannot gain a new attempt after this check.
    let open_ci_attempts = storage_query!(
        &mut *tx,
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM organization_ci_attempts
             WHERE org_id = $1 AND started_ms < $2 AND finished_ms IS NULL"
        )
        .bind(org_id)
        .bind(day_millis(until)),
        fetch_one
    )?;
    let report = load_usage_history(tx, org_id, from, until).await?;
    let mut storage_sample_days = 0;
    let mut storage_byte_days = 0i128;
    let mut ci_covered_days = 0;
    let mut ci_local_run_ms = 0i128;
    let mut ci_runner_run_ms = 0i128;
    for day in &report.days {
        if let Some(sample) = &day.storage {
            storage_sample_days += 1;
            storage_byte_days += i128::from(sample.usage.used_bytes);
        }
        if let Some(ci) = &day.ci {
            ci_covered_days += 1;
            ci_local_run_ms += i128::from(ci.local_run_ms);
            ci_runner_run_ms += i128::from(ci.runner_run_ms);
        }
    }
    Ok(OrganizationUsageStatement {
        format_version: 1,
        month,
        period_closed: today >= end,
        storage_sample_days,
        ci_covered_days,
        storage_byte_days: storage_byte_days.to_string(),
        ci_local_run_ms: ci_local_run_ms.to_string(),
        ci_runner_run_ms: ci_runner_run_ms.to_string(),
        open_ci_attempts,
        finalized_at: None,
        report,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Access, Database, Identity, Pool};
    use sha2::{Digest, Sha256};

    #[tokio::test]
    async fn closed_statement_is_idempotent_and_retains_its_observations() -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        let store = Store::open(
            &Database::Sqlite(dir.path().join("statement.db")),
            Access::ReadWrite,
        )
        .await?;
        store.migrate().await?;
        let Pool::Sqlite(pool) = &store.pool else {
            unreachable!()
        };
        let end = jiff::tz::Offset::UTC
            .to_datetime(Timestamp::now())
            .date()
            .first_of_month();
        let from = end
            .checked_sub(Span::new().months(1))
            .context("previous month")?;
        let started = jiff::tz::Offset::UTC.to_timestamp(from.at(0, 0, 0, 0))?;
        let actor = Identity {
            id: store
                .create_user(
                    "finance-admin",
                    "finance@example.test",
                    "statement-test-password",
                    true,
                    false,
                )
                .await?,
            username: "finance-admin".into(),
            email: "finance@example.test".into(),
            is_admin: true,
            email_verified_at: None,
        };
        let token = b"statement-test-token";
        let request = CiRequestContext {
            actor: &actor,
            ip: "",
            user_agent: "",
        };
        sqlx::query(
            "INSERT INTO tokens(user_id, name, token_hash, created_at) VALUES ($1, 'test', $2, $3)",
        )
        .bind(actor.id)
        .bind(hex::encode(Sha256::digest(token)))
        .bind(now())
        .execute(pool)
        .await?;
        let org = sqlx::query_scalar(
            "INSERT INTO orgs(name, creator_id, created_at, updated_at)
            VALUES ('monthly-usage', $1, $2, $2) RETURNING id",
        )
        .bind(actor.id)
        .bind(started.to_string())
        .fetch_one(pool)
        .await?;
        sqlx::query("UPDATE organization_usage_state SET tracked_since_ms = $1 WHERE id = 1")
            .bind(day_millis(from))
            .execute(pool)
            .await?;
        sqlx::query(
            "INSERT INTO organization_storage_samples
            VALUES ($1, $2, $2, 0, 9007199254740993, 0, 0, 0, 0, 0, 8192)",
        )
        .bind(org)
        .bind(day_millis(from))
        .execute(pool)
        .await?;
        sqlx::query(
            "INSERT INTO organization_ci_attempts
            (org_id, repo_id, pipeline_id, job_id, executor, started_ms)
            VALUES ($1, 1, 1, 1, 'runner', $2)",
        )
        .bind(org)
        .bind(day_millis(end) - 60_000)
        .execute(pool)
        .await?;

        let finalize = || {
            store.finalize_monthly_usage(
                org,
                from,
                AccountCredential::PersonalToken(token),
                &request,
            )
        };
        assert!(matches!(
            finalize().await,
            Err(OrganizationResourceError::StatementUnavailable)
        ));
        sqlx::query("UPDATE organization_ci_attempts SET finished_ms = $1, outcome = 'success' WHERE org_id = $2")
            .bind(day_millis(end) + 60_000).bind(org).execute(pool).await?;
        let (first, repeated) = tokio::try_join!(finalize(), finalize())
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        assert_eq!(first.finalized_at, repeated.finalized_at);
        assert!(first.finalized_at.is_some());
        assert_eq!(first.storage_sample_days, 1);
        assert_eq!(first.storage_byte_days, "9007199254740993");
        assert_eq!(first.ci_runner_run_ms, "60000");
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_events WHERE action = 'org.usage.month.finalize'",
        )
        .fetch_one(pool)
        .await?;
        assert_eq!(count, 1);

        sqlx::query("DELETE FROM organization_storage_samples WHERE org_id = $1")
            .bind(org)
            .execute(pool)
            .await?;
        let read = store
            .begin_organization_resource_read(
                "monthly-usage",
                actor.id,
                AccountCredential::PersonalToken(token),
            )
            .await
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        let saved = read
            .monthly_usage(from)
            .await
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        assert_eq!(serde_json::to_value(saved)?, serde_json::to_value(first)?);
        Ok(())
    }
}
