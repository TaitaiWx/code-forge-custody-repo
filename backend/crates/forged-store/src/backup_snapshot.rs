use std::{path::Path, time::Duration};

use anyhow::{Context, Result};
use sqlx::{
    ConnectOptions, Connection,
    sqlite::{SqliteConnectOptions, SqliteJournalMode},
};

pub async fn copy_sqlite_for_backup(source: &Path, snapshot: &Path) -> Result<()> {
    let mut live = SqliteConnectOptions::new()
        .filename(source)
        .read_only(true)
        .create_if_missing(false)
        .busy_timeout(Duration::from_secs(5))
        .connect()
        .await
        .context("open SQLite source for backup")?;
    let path = snapshot
        .to_str()
        .context("SQLite snapshot path is not UTF-8")?;
    sqlx::query("VACUUM INTO $1")
        .bind(path)
        .execute(&mut live)
        .await
        .context("create consistent SQLite snapshot")?;
    live.close()
        .await
        .context("close live SQLite backup reader")?;

    // The archive omits rebuildable CI cache objects. Update only the
    // copy and keep it self-contained without a separate WAL file.
    let mut copy = SqliteConnectOptions::new()
        .filename(snapshot)
        .create_if_missing(false)
        .journal_mode(SqliteJournalMode::Delete)
        .connect()
        .await
        .context("open the SQLite backup copy")?;
    let mut tx = copy.begin().await?;
    for table in ["ci_cache", "ci_cache_blob_deletions"] {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = $1)",
        )
        .bind(table)
        .fetch_one(&mut *tx)
        .await?;
        if exists {
            sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table}")))
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await.context("commit SQLite backup metadata")?;
    copy.close().await.context("close SQLite backup copy")
}
