use super::*;
use crate::{Access, Database};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::{sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::sync::Notify;

const CANARY_CREATED_AT: &str = "2025-01-01T00:00:00Z";
const CANARY_USER: &str = "
    INSERT INTO users(id, username, email, password_hash, created_at, updated_at) VALUES
        (1, 'canary', 'canary@example.test', 'canary-password-hash', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z');";

async fn open_sqlite(dir: &TempDir) -> Result<Store> {
    Store::open(
        &Database::Sqlite(dir.path().join("forge.sqlite")),
        Access::ReadWrite,
    )
    .await
}

fn sqlite_pool(store: &Store) -> &SqlitePool {
    let Pool::Sqlite(pool) = &store.pool else {
        unreachable!("expected a SQLite store");
    };
    pool
}

#[tokio::test]
async fn sqlite_shutdown_waits_for_returning_writer_to_checkpoint() -> Result<()> {
    let dir = TempDir::new()?;
    let options = SqliteConnectOptions::new()
        .filename(dir.path().join("forge.sqlite"))
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal);
    let returning = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let on_return = returning.clone();
    let on_release = release.clone();
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .after_release(move |_, _| {
            let returning = on_return.clone();
            let release = on_release.clone();
            Box::pin(async move {
                returning.notify_one();
                release.notified().await;
                Ok(true)
            })
        })
        .connect_lazy_with(options);
    let store = Store {
        pool: Pool::Sqlite(pool),
        access: Access::ReadWrite,
    };
    sqlx::query("CREATE TABLE checkpoint_test (id INTEGER)")
        .execute(sqlite_pool(&store))
        .await?;
    tokio::time::timeout(Duration::from_secs(3), returning.notified()).await?;
    let wal = dir.path().join("forge.sqlite-wal");
    assert!(wal.is_file());

    let mut close = Box::pin(store.close_sqlite());
    tokio::select! {
        biased;
        _ = &mut close => panic!("shutdown returned while the connection was still in use"),
        _ = std::future::ready(()) => (),
    }
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(3), close).await??;
    assert!(!wal.exists(), "shutdown left the WAL behind");
    assert!(!dir.path().join("forge.sqlite-shm").exists());
    Ok(())
}

#[tokio::test]
async fn sqlite_fresh_install_and_repeated_migration_keep_canary_data() -> Result<()> {
    let dir = TempDir::new()?;
    let store = open_sqlite(&dir).await?;
    let expected = versions(false)?;
    assert_eq!(store.schema_status().await?.pending, expected);
    store.migrate().await?;
    check_schema(&store, &expected).await?;

    let pool = sqlite_pool(&store);
    sqlx::raw_sql(CANARY_USER).execute(pool).await?;
    use sha2::{Digest, Sha256};
    let token = format!("{}canary", crate::PERSONAL_ACCESS_TOKEN_PREFIX);
    sqlx::query(
        "INSERT INTO tokens(user_id, name, token_hash, created_at) VALUES (1, 'canary', $2, $1)",
    )
    .bind(CANARY_CREATED_AT)
    .bind(hex::encode(Sha256::digest(token.as_bytes())))
    .execute(pool)
    .await?;

    store.migrate().await?;
    check_schema(&store, &expected).await?;
    let owner = store.identity_for_token(token.as_bytes()).await?.unwrap();
    assert_eq!(owner.username, "canary");
    sqlx::query("UPDATE tokens SET expires_at = $1 WHERE user_id = $2")
        .bind(jiff::Timestamp::now().as_second())
        .bind(owner.id)
        .execute(pool)
        .await?;
    assert!(store.identity_for_token(token.as_bytes()).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn sqlite_refuses_unknown_versions_and_preserves_data() -> Result<()> {
    let dir = TempDir::new()?;
    let store = open_sqlite(&dir).await?;
    let pool = sqlite_pool(&store);
    sqlx::raw_sql(
        "CREATE TABLE schema_version (version INTEGER PRIMARY KEY);
         INSERT INTO schema_version VALUES (81);
         CREATE TABLE users (username TEXT);
         INSERT INTO users VALUES ('canary');",
    )
    .execute(pool)
    .await?;

    let error = store.migrate().await.expect_err("unknown schema version");
    assert!(
        format!("{error:#}").contains("does not recognize"),
        "{error:#}"
    );
    assert_eq!(store.schema_status().await?.applied, [81]);
    let username: String = sqlx::query_scalar("SELECT username FROM users")
        .fetch_one(pool)
        .await?;
    assert_eq!(username, "canary");
    Ok(())
}

#[tokio::test]
async fn sqlite_refuses_unversioned_schema_without_writing_migration_ledger() -> Result<()> {
    let dir = TempDir::new()?;
    let store = open_sqlite(&dir).await?;
    let pool = sqlite_pool(&store);
    sqlx::query("CREATE TABLE users (username TEXT)")
        .execute(pool)
        .await?;

    let error = store
        .migrate()
        .await
        .expect_err("unversioned schema is not empty");
    assert!(
        format!("{error:#}").contains("empty SQLite database"),
        "{error:#}"
    );
    let objects: Vec<String> = sqlx::query_scalar("SELECT name FROM sqlite_schema")
        .fetch_all(pool)
        .await?;
    assert_eq!(objects, ["users"]);
    Ok(())
}

#[tokio::test]
async fn sqlite_rebuild_that_breaks_foreign_keys_rolls_back() -> Result<()> {
    let dir = TempDir::new()?;
    let store = open_sqlite(&dir).await?;
    store.migrate().await?;
    let pool = sqlite_pool(&store);
    sqlx::raw_sql(
        "CREATE TABLE parent (id INTEGER PRIMARY KEY);
         CREATE TABLE child (parent_id INTEGER REFERENCES parent(id) ON DELETE CASCADE);
         INSERT INTO parent VALUES (42);
         INSERT INTO child VALUES (42);",
    )
    .execute(pool)
    .await?;

    let mut migrations = files(false)?;
    let pending = migrations.last().context("empty migration set")?.version + 1;
    migrations.push(Migration {
        version: pending,
        name: format!("{pending:04}_rebuild_parent.sql"),
        sql: concat!(
            "-- sqlite: rebuild referenced table\n",
            "CREATE TABLE parent_new (id INTEGER PRIMARY KEY);
             DROP TABLE parent;
             ALTER TABLE parent_new RENAME TO parent;"
        ),
    });
    let mut connection = pool.acquire().await?.detach();
    let error = run_sqlite_migration(
        &mut connection,
        &migrations,
        &migrations[migrations.len() - 1],
    )
    .await
    .expect_err("replacing the parent table would orphan child rows");
    assert!(
        format!("{error:#}").contains("foreign key violation"),
        "{error:#}"
    );
    let foreign_keys: bool = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&mut connection)
        .await?;
    assert!(foreign_keys);
    let parent_id: i64 =
        sqlx::query_scalar("SELECT p.id FROM parent p JOIN child c ON c.parent_id = p.id")
            .fetch_one(&mut connection)
            .await?;
    assert_eq!(parent_id, 42);
    check_schema(&store, &versions(false)?).await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_fresh_schema_reads_explicit_npm_dist_tags() -> Result<()> {
    let dir = TempDir::new()?;
    let store = open_sqlite(&dir).await?;
    store.migrate().await?;
    let pool = sqlite_pool(&store);
    sqlx::raw_sql(CANARY_USER).execute(pool).await?;
    sqlx::raw_sql(
        "INSERT INTO packages(id, owner_id, owner_login, registry, name, created_at, updated_at)
             VALUES (5, 1, 'canary', 'npm', 'pkg', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z');
         INSERT INTO package_versions(package_id, version, uploaded_at)
             VALUES (5, '1.0.0', '2025-01-01T00:00:00Z'), (5, '2.0.0', '2025-01-02T00:00:00Z');
         INSERT INTO npm_dist_tags VALUES (5, 'latest', '1.0.0'), (5, 'beta', '2.0.0');",
    )
    .execute(pool)
    .await?;

    let state = store.npm_package_state(5).await?;
    assert_eq!(state.tags.get("latest").map(String::as_str), Some("1.0.0"));
    assert_eq!(state.tags.get("beta").map(String::as_str), Some("2.0.0"));
    Ok(())
}

#[tokio::test]
async fn notification_delivery_does_not_replay_old_inbox_entries() -> Result<()> {
    let dir = TempDir::new()?;
    let store = open_sqlite(&dir).await?;
    let migrations = files(false)?;
    let mut db = sqlite_pool(&store).acquire().await?;
    for migration in &migrations[..2] {
        run_sqlite_migration(&mut db, &migrations, migration).await?;
    }
    drop(db);
    verify_inbox_upgrade(&store).await
}

#[tokio::test]
async fn notification_mail_lease_prevents_replay_and_rechecks_access() -> Result<()> {
    use crate::MailOutcome;
    let dir = TempDir::new()?;
    let store = open_sqlite(&dir).await?;
    store.migrate().await?;
    let db = sqlite_pool(&store);
    sqlx::raw_sql(CANARY_USER).execute(db).await?;
    sqlx::raw_sql(
        "UPDATE users SET email_verified_at=created_at;
        INSERT INTO repos (id,owner_id,name,created_at,updated_at) VALUES (1,1,'test','t','t');",
    )
    .execute(db)
    .await?;
    sqlx::query("INSERT INTO notifications(user_id,repo_id,kind,summary,url,created_at,mail_due_ms) VALUES(1,1,'review_requested','Review','/review',$1,0)")
        .bind(crate::catalog::now()).execute(db).await?;
    let at = jiff::Timestamp::now();
    let first = store.claim_notification_mail(at).await?.pop().unwrap();
    assert!(store.claim_notification_mail(at).await?.is_empty());
    assert!(!store.notification_mail_payload(&first).await?.is_empty());
    store
        .finish_notification_mail(&first, MailOutcome::Retry)
        .await?;
    assert!(store.claim_notification_mail(at).await?.is_empty());
    let next = store
        .claim_notification_mail(at + jiff::SignedDuration::from_mins(1))
        .await?
        .pop()
        .unwrap();
    store
        .finish_notification_mail(&first, MailOutcome::Sent)
        .await?;
    assert!(!store.notification_mail_payload(&next).await?.is_empty());
    sqlx::query("UPDATE repos SET deleted_at='gone'")
        .execute(db)
        .await?;
    assert!(store.notification_mail_payload(&next).await?.is_empty());
    store
        .finish_notification_mail(&next, MailOutcome::Skipped)
        .await?;
    assert!(
        store
            .claim_notification_mail(at + jiff::SignedDuration::from_hours(1))
            .await?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn pipeline_completion_notifies_current_watchers_once() -> Result<()> {
    let dir = TempDir::new()?;
    let store = open_sqlite(&dir).await?;
    store.migrate().await?;
    let db = sqlite_pool(&store);
    sqlx::raw_sql(CANARY_USER).execute(db).await?;
    sqlx::raw_sql(WATCHED_PIPELINE).execute(db).await?;
    check_pipeline_notification(&store).await
}
