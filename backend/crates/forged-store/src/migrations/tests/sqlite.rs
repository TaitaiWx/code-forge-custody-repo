use super::*;
use crate::{Access, Database};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::{sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::sync::Notify;

const FIXTURE_TIME: &str = "2025-01-01T00:00:00Z";
const NAMESPACE_MIGRATION: i64 = 40;
const LEGACY_OWNERS: &str = "
    INSERT INTO users(id, username, email, password_hash, created_at, updated_at) VALUES
        (1, 'legacy-owner', 'owner@example.test', 'fixture', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z'),
        (2, 'legacy-contributor', 'contributor@example.test', 'fixture', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z');
    INSERT INTO orgs(id, name, creator_id, created_at, updated_at)
        VALUES (1, 'legacy-org', 1, '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z');";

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

async fn apply_migrations_through(store: &Store, version: i64) -> Result<()> {
    let migrations = files(false)?;
    let pool = sqlite_pool(store);
    let mut connection = pool.acquire().await?.detach();
    sqlx::query(CREATE_VERSIONS)
        .execute(&mut connection)
        .await?;
    let mut expected = Vec::new();
    for migration in migrations
        .iter()
        .take_while(|migration| migration.version <= version)
    {
        run_sqlite_migration(&mut connection, &migrations, migration).await?;
        expected.push(migration.version);
        let applied: Vec<i64> = sqlx::query_scalar(SELECT_VERSIONS)
            .fetch_all(&mut connection)
            .await?;
        assert_eq!(applied, expected, "after {}", migration.name);
    }
    assert_eq!(expected.last(), Some(&version));
    let foreign_keys: bool = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&mut connection)
        .await?;
    assert!(foreign_keys);
    Ok(())
}

async fn seed_legacy_owners(store: &Store, before: i64) -> Result<()> {
    apply_migrations_through(store, before - 1).await?;
    sqlx::raw_sql(LEGACY_OWNERS)
        .execute(sqlite_pool(store))
        .await?;
    Ok(())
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
async fn sqlite_applies_each_migration_in_order() -> Result<()> {
    let dir = TempDir::new()?;
    let store = open_sqlite(&dir).await?;
    let expected = versions(false)?;
    apply_migrations_through(&store, *expected.last().context("empty migration list")?).await?;
    check_schema(&store, &expected).await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_fresh_install_and_repeated_upgrade_keep_canary_data() -> Result<()> {
    let dir = TempDir::new()?;
    let store = open_sqlite(&dir).await?;
    let expected = versions(false)?;
    assert_eq!(store.schema_status().await?.pending, expected);
    store.migrate().await?;
    check_schema(&store, &expected).await?;

    let pool = sqlite_pool(&store);
    sqlx::raw_sql(LEGACY_OWNERS).execute(pool).await?;
    sqlx::query("INSERT INTO tokens(user_id, name, token_hash, created_at) VALUES (1, 'canary', 'fixture-hash', $1)")
        .bind(FIXTURE_TIME)
        .execute(pool)
        .await?;

    store.migrate().await?;
    check_schema(&store, &expected).await?;
    let owner: String = sqlx::query_scalar(
        "SELECT u.username FROM tokens t JOIN users u ON u.id = t.user_id WHERE t.token_hash = 'fixture-hash'",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(owner, "legacy-owner");
    Ok(())
}

#[tokio::test]
async fn sqlite_legacy_namespace_upgrade_keeps_relationships_and_repo_ids() -> Result<()> {
    let dir = TempDir::new()?;
    let store = open_sqlite(&dir).await?;
    seed_legacy_owners(&store, NAMESPACE_MIGRATION).await?;
    let pool = sqlite_pool(&store);
    sqlx::raw_sql(
        "INSERT INTO repos(id, owner_id, org_id, parent_id, name, created_at, updated_at, deleted_at) VALUES
            (10, 1, 1, NULL, 'project', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z'),
            (11, 2, NULL, 10, 'fork', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z', ''),
            (12, 1, NULL, NULL, 'discarded', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z', '');
         DELETE FROM repos WHERE id = 12;
         UPDATE users SET deleted_at = '2025-01-01T00:00:00Z' WHERE id = 1;
         INSERT INTO issues(id, repo_id, number, title, author_id, created_at, updated_at)
             VALUES (20, 10, 1, 'Existing issue', 1, '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z');",
    )
    .execute(pool)
    .await?;

    store.migrate().await?;
    check_schema(&store, &versions(false)?).await?;
    let (workspace_kind, workspace_owner, deleted_at, author, parent): (
        String,
        i64,
        String,
        i64,
        i64,
    ) = sqlx::query_as(
        "SELECT w.kind, w.owner_id, r.deleted_at, i.author_id, f.parent_id
             FROM repos r JOIN repository_workspaces w ON w.repo_id = r.id
             JOIN issues i ON i.repo_id = r.id AND i.id = 20
             JOIN repos f ON f.parent_id = r.id AND f.id = 11
             WHERE r.id = 10",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(workspace_kind, "organization");
    assert_eq!((workspace_owner, author, parent), (1, 1, 10));
    assert!(deleted_at.is_empty());

    let new_repo: i64 = sqlx::query_scalar(
        "INSERT INTO repos(owner_id, name, created_at, updated_at) VALUES (1, 'PROJECT', $1, $1) RETURNING id",
    )
    .bind(FIXTURE_TIME)
    .fetch_one(pool)
    .await?;
    assert!(new_repo > 12, "repository ID {new_repo} was reused");
    let invalid = sqlx::query(
        "INSERT INTO repo_collaborators(repo_id, user_id, perm, created_at) VALUES (-1, 1, 'read', $1)",
    )
    .bind(FIXTURE_TIME)
    .execute(pool)
    .await
    .expect_err("missing repository must violate the foreign key");
    assert!(
        invalid
            .as_database_error()
            .is_some_and(|error| error.is_foreign_key_violation())
    );
    Ok(())
}

#[tokio::test]
async fn sqlite_namespace_collision_leaves_legacy_data_intact() -> Result<()> {
    let dir = TempDir::new()?;
    let store = open_sqlite(&dir).await?;
    seed_legacy_owners(&store, NAMESPACE_MIGRATION).await?;
    let pool = sqlite_pool(&store);
    sqlx::query(
        "INSERT INTO repos(owner_id, org_id, name, created_at, updated_at)
            VALUES (1, 1, 'duplicate', $1, $1), (2, 1, 'duplicate', $1, $1)",
    )
    .bind(FIXTURE_TIME)
    .execute(pool)
    .await?;

    let error = store.migrate().await.expect_err("namespace collision");
    assert!(
        format!("{error:#}")
            .contains(r#"duplicate repository "duplicate" in namespace "legacy-org""#),
        "unexpected migration failure: {error:#}"
    );
    let status = store.schema_status().await?;
    assert_eq!(status.applied.last(), Some(&(NAMESPACE_MIGRATION - 1)));
    assert_eq!(status.pending.first(), Some(&NAMESPACE_MIGRATION));
    let owners: Vec<i64> =
        sqlx::query_scalar("SELECT owner_id FROM repos WHERE org_id = 1 ORDER BY owner_id")
            .fetch_all(pool)
            .await?;
    assert_eq!(owners, [1, 2]);
    Ok(())
}

#[tokio::test]
async fn sqlite_legacy_cache_upgrade_queues_ambiguous_blobs_for_cleanup() -> Result<()> {
    let dir = TempDir::new()?;
    let store = open_sqlite(&dir).await?;
    seed_legacy_owners(&store, 43).await?;
    let pool = sqlite_pool(&store);
    sqlx::raw_sql(
        "INSERT INTO repos(id, owner_id, name, created_at, updated_at)
            VALUES (10, 1, 'project', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z');
         INSERT INTO ci_cache(repo_id, cache_key, version_hash, blob_path, blob_size, sha256, created_at, last_used_at) VALUES
            (10, 'key1', 'v1', 'ci-cache/10/shared.blob', 42, 'digest', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z'),
            (10, 'key2', 'v1', 'ci-cache/10/shared.blob', 42, 'digest', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z'),
            (10, 'key3', 'v1', 'ci-cache/10/unique.blob', 42, 'digest', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z');",
    )
    .execute(pool)
    .await?;

    store.migrate().await?;
    let retained: Vec<String> =
        sqlx::query_scalar("SELECT blob_path FROM ci_cache WHERE repo_id = 10")
            .fetch_all(pool)
            .await?;
    assert_eq!(retained, ["ci-cache/10/unique.blob"]);

    // A cascade from the parent repository must enqueue the last valid payload too.
    sqlx::query("DELETE FROM repos WHERE id = 10")
        .execute(pool)
        .await?;
    let deletions: Vec<String> = sqlx::query_scalar(
        "SELECT blob_path FROM ci_cache_blob_deletions WHERE repo_id = 10 ORDER BY blob_path",
    )
    .fetch_all(pool)
    .await?;
    assert_eq!(
        deletions,
        ["ci-cache/10/shared.blob", "ci-cache/10/unique.blob"]
    );
    Ok(())
}

#[tokio::test]
async fn sqlite_legacy_registry_upgrade_keeps_package_versions_and_uploads() -> Result<()> {
    let dir = TempDir::new()?;
    let store = open_sqlite(&dir).await?;
    seed_legacy_owners(&store, 44).await?;
    let pool = sqlite_pool(&store);
    sqlx::raw_sql(
        "INSERT INTO packages(id, owner_id, owner_login, registry, name, created_at, updated_at)
            VALUES (10, 1, 'legacy-owner', 'docker', 'app', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z');
         INSERT INTO package_versions(id, package_id, version, digest, uploaded_by, uploaded_at)
            VALUES (20, 10, 'latest', 'fixture-digest', 1, '2025-01-01T00:00:00Z');
         INSERT INTO package_uploads(uuid, package_id, registry, actor_id, started_at)
            VALUES ('legacy-upload', 10, 'docker', 1, '2025-01-01T00:00:00Z');",
    )
    .execute(pool)
    .await?;

    store.migrate().await?;
    let (owner, org, digest, uploader): (i64, Option<i64>, String, i64) = sqlx::query_as(
        "SELECT p.owner_id, p.org_id, v.digest, u.actor_id
         FROM packages p JOIN package_versions v ON v.package_id = p.id AND v.id = 20
         JOIN package_uploads u ON u.package_id = p.id AND u.uuid = 'legacy-upload'
         WHERE p.id = 10",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(owner, 1);
    assert_eq!(org, None);
    assert_eq!(digest, "fixture-digest");
    assert_eq!(uploader, 1);
    Ok(())
}
