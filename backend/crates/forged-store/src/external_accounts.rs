use std::sync::Arc;

use anyhow::{Context, Result, anyhow};

use crate::lfs_write::{UploadTransaction, storage_query};

pub(crate) async fn claim_external_subject(
    tx: &mut UploadTransaction,
    kind: &str,
    issuer: &str,
    subject: &str,
    id: i64,
) -> Result<bool> {
    let owner: Option<i64> = storage_query!(
        tx,
        sqlx::query_scalar(
            "INSERT INTO sso_subject_owners
        (kind, issuer, subject, user_id) VALUES ($1, $2, $3, $4)
        ON CONFLICT (kind, issuer, subject) DO UPDATE SET user_id = excluded.user_id
        WHERE sso_subject_owners.user_id = excluded.user_id RETURNING user_id"
        )
        .bind(kind)
        .bind(issuer)
        .bind(subject)
        .bind(id),
        fetch_optional
    )
    .context("claim external subject ownership")?;
    Ok(owner.is_some())
}

pub(crate) async fn available_username(
    tx: &mut UploadTransaction,
    preferred: &str,
    email: &str,
) -> Result<String> {
    let derived = email
        .split_once('@')
        .map(|(local, _)| local)
        .unwrap_or_default();
    let preferred = sanitize_username(preferred);
    let derived = sanitize_username(derived);
    let collate = tx.locking_sql("$1", "CAST($1 AS citext)");
    let sql = Arc::new(format!(
        "SELECT EXISTS(SELECT 1 FROM users WHERE username = {collate}
        UNION ALL SELECT 1 FROM orgs WHERE lower(name) = lower(CAST($1 AS TEXT)))"
    ));
    for base in [preferred.as_str(), derived.as_str()] {
        if base.is_empty() {
            continue;
        }
        let names = std::iter::once(base.to_owned())
            .chain((2..=99).map(|suffix| format!("{base}{suffix}")));
        for name in names {
            let used: bool = storage_query!(
                tx,
                sqlx::query_scalar(sqlx::AssertSqlSafe(Arc::clone(&sql))).bind(&name),
                fetch_one
            )?;
            if !used {
                return Ok(name);
            }
        }
    }
    let mut random = [0; 8];
    getrandom::fill(&mut random)
        .map_err(|error| anyhow!("generate an external account username: {error}"))?;
    Ok(format!("user-{}", hex::encode(random)))
}

fn sanitize_username(value: &str) -> String {
    let mut name: String = value
        .chars()
        .filter_map(|ch| match ch {
            '.' => Some('-'),
            ch if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') => Some(ch),
            _ => None,
        })
        .take(30)
        .collect();
    if name
        .as_bytes()
        .first()
        .is_some_and(|byte| !byte.is_ascii_alphabetic())
    {
        name.insert(0, 'u');
        name.truncate(30);
    }
    name
}
