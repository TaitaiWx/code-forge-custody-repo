use crate::{Pool, Store, postgres::PostgresPool};
use anyhow::{Context, Result, bail, ensure};
use include_dir::{Dir, include_dir};
use serde::Serialize;
use sqlx::{AssertSqlSafe, Connection, PgConnection, SqliteConnection, SqlitePool};
use std::collections::BTreeSet;

#[cfg(test)]
mod tests;

static MIGRATIONS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/migrations");

// Versions 1 through 80 were used by pre-release builds.
const FIRST_RELEASE_SCHEMA_VERSION: i64 = 81;
const CREATE_VERSIONS: &str =
    "CREATE TABLE IF NOT EXISTS schema_version (version INTEGER PRIMARY KEY)";
const SELECT_VERSIONS: &str = "SELECT CAST(version AS BIGINT) FROM schema_version ORDER BY version";
pub(crate) const POSTGRES_SCHEMA_LOCK_KEY: &str =
    "hashtextextended(current_database() || ':' || current_schema() || ':forged-schema', 0)";
const SQLITE_REBUILD: &str = "-- sqlite: rebuild referenced table\n";

#[derive(Serialize)]
pub struct SchemaStatus {
    pub applied: Vec<i64>,
    pub pending: Vec<i64>,
    pub unknown: Vec<i64>,
}

pub(crate) struct Migration {
    pub(crate) version: i64,
    pub(crate) name: String,
    sql: &'static str,
}

pub(crate) fn files(postgres: bool) -> Result<Vec<Migration>> {
    let backend = if postgres { "postgres" } else { "sqlite" };
    let dir = MIGRATIONS
        .get_dir(backend)
        .with_context(|| format!("{backend} migrations missing from build"))?;
    let mut migrations = Vec::new();
    for file in dir.files() {
        if file.path().extension().and_then(|part| part.to_str()) != Some("sql") {
            continue;
        }
        let name = file
            .path()
            .file_name()
            .and_then(|part| part.to_str())
            .context("invalid embedded migration name")?;
        let (number, _) = name.split_once('_').context("missing migration version")?;
        migrations.push(Migration {
            version: number.parse().context("invalid migration version")?,
            name: name.to_owned(),
            sql: file.contents_utf8().context("migration is not UTF-8")?,
        });
    }
    migrations.sort_unstable_by_key(|file| file.version);
    let first = migrations.first().context("empty migration set")?;
    ensure!(
        first.version == FIRST_RELEASE_SCHEMA_VERSION,
        "migration set must start at version {FIRST_RELEASE_SCHEMA_VERSION}",
    );
    ensure!(
        migrations
            .windows(2)
            .all(|pair| pair[0].version < pair[1].version),
        "duplicate migration version",
    );
    Ok(migrations)
}

impl Store {
    pub async fn schema_status(&self) -> Result<SchemaStatus> {
        let applied: Vec<i64> = match &self.pool {
            Pool::Sqlite(pool) => {
                let exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'schema_version' AND type = 'table')",
                )
                .fetch_one(pool)
                .await?;
                if exists {
                    sqlx::query_scalar(SELECT_VERSIONS).fetch_all(pool).await?
                } else {
                    Vec::new()
                }
            }
            Pool::Postgres(pool) => {
                let exists: bool =
                    sqlx::query_scalar("SELECT to_regclass('schema_version') IS NOT NULL")
                        .fetch_one(pool)
                        .await?;
                if exists {
                    sqlx::query_scalar(SELECT_VERSIONS).fetch_all(pool).await?
                } else {
                    Vec::new()
                }
            }
        };
        let known: BTreeSet<_> = files(matches!(&self.pool, Pool::Postgres(_)))?
            .into_iter()
            .map(|migration| migration.version)
            .collect();
        let installed: BTreeSet<_> = applied.iter().copied().collect();
        Ok(SchemaStatus {
            applied,
            pending: known.difference(&installed).copied().collect(),
            unknown: installed.difference(&known).copied().collect(),
        })
    }

    pub async fn migrate(&self) -> Result<()> {
        self.require_write_access()?;
        match &self.pool {
            Pool::Sqlite(pool) => migrate_sqlite(pool).await,
            Pool::Postgres(pool) => migrate_postgres(pool).await,
        }
    }
}

pub(crate) fn verify_history(applied: &[i64], migrations: &[Migration]) -> Result<()> {
    for version in applied {
        ensure!(
            !(1..FIRST_RELEASE_SCHEMA_VERSION).contains(version),
            "pre-release Forge database at migration {version} cannot be upgraded to this release; use a fresh database",
        );
        ensure!(
            migrations
                .binary_search_by_key(version, |entry| entry.version)
                .is_ok(),
            "schema includes migration {version}, which this version of forged does not recognize",
        );
    }
    ensure!(
        migrations
            .iter()
            .take(applied.len())
            .map(|migration| migration.version)
            .eq(applied.iter().copied()),
        "installed Forge migration history is incomplete",
    );
    Ok(())
}

async fn migrate_postgres(pool: &PostgresPool) -> Result<()> {
    let migrations = files(true)?;
    // Read the version table from a new snapshot after acquiring the advisory lock.
    let mut transaction = pool
        .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED, READ WRITE")
        .await
        .context("PostgreSQL must allow schema writes")?;
    sqlx::query(AssertSqlSafe(format!(
        "SELECT pg_advisory_xact_lock({POSTGRES_SCHEMA_LOCK_KEY})"
    )))
    .execute(&mut *transaction)
    .await
    .context("lock PostgreSQL schema")?;
    sqlx::query(CREATE_VERSIONS)
        .execute(&mut *transaction)
        .await?;
    let applied: Vec<i64> = sqlx::query_scalar(SELECT_VERSIONS)
        .fetch_all(&mut *transaction)
        .await?;
    verify_history(&applied, &migrations)?;
    if applied.is_empty() {
        let empty: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS (
                SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                WHERE n.nspname = current_schema() AND c.relkind IN ('r','p','v','m','f','S')
                  AND c.relname <> 'schema_version'
            )",
        )
        .fetch_one(&mut *transaction)
        .await?;
        ensure!(
            empty,
            "first Forge release requires an empty PostgreSQL schema"
        );
    }
    for migration in &migrations[applied.len()..] {
        apply_postgres(&mut transaction, migration)
            .await
            .with_context(|| format!("apply {}", migration.name))?;
    }
    transaction.commit().await?;
    Ok(())
}

pub(crate) async fn check_postgres_schema(connection: &mut PgConnection) -> Result<()> {
    let applied: Vec<i64> = sqlx::query_scalar(SELECT_VERSIONS)
        .fetch_all(connection)
        .await?;
    let migrations = files(true)?;
    verify_history(&applied, &migrations)?;
    ensure!(
        migrations.len() == applied.len(),
        "PostgreSQL endpoint schema must match this Forge build"
    );
    Ok(())
}

pub(crate) async fn apply_postgres(
    connection: &mut PgConnection,
    migration: &Migration,
) -> Result<()> {
    sqlx::raw_sql(migration.sql)
        .execute(&mut *connection)
        .await?;
    let insert = "INSERT INTO schema_version(version) VALUES (CAST($1 AS BIGINT))";
    sqlx::query(insert)
        .bind(migration.version)
        .execute(&mut *connection)
        .await?;
    Ok(())
}

async fn migrate_sqlite(pool: &SqlitePool) -> Result<()> {
    let migrations = files(false)?;
    // Detach so a cancelled migration with foreign keys temporarily disabled
    // cannot return a misconfigured connection to the pool.
    let mut connection = pool.acquire().await?.detach();
    for migration in &migrations {
        run_sqlite_migration(&mut connection, &migrations, migration).await?;
    }
    Ok(())
}

async fn run_sqlite_migration(
    connection: &mut SqliteConnection,
    migrations: &[Migration],
    migration: &Migration,
) -> Result<()> {
    let rebuild = migration.sql.starts_with(SQLITE_REBUILD);
    if rebuild {
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut *connection)
            .await?;
    }
    let applied = apply_sqlite(connection, migrations, migration, rebuild).await;
    if rebuild {
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(connection)
            .await?;
    }
    applied.with_context(|| format!("apply {}", migration.name))
}

async fn apply_sqlite(
    connection: &mut SqliteConnection,
    migrations: &[Migration],
    migration: &Migration,
    rebuild: bool,
) -> Result<()> {
    let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query(CREATE_VERSIONS)
        .execute(&mut *transaction)
        .await?;
    let applied: Vec<i64> = sqlx::query_scalar(SELECT_VERSIONS)
        .fetch_all(&mut *transaction)
        .await?;
    verify_history(&applied, migrations)?;
    if applied.binary_search(&migration.version).is_ok() {
        transaction.commit().await?;
        return Ok(());
    }
    if applied.is_empty() {
        let empty: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS (
                SELECT 1 FROM main.sqlite_schema
                WHERE name <> 'schema_version' AND name NOT GLOB 'sqlite_*'
            )",
        )
        .fetch_one(&mut *transaction)
        .await?;
        ensure!(
            empty,
            "first Forge release requires an empty SQLite database"
        );
    }
    sqlx::raw_sql(migration.sql)
        .execute(&mut *transaction)
        .await?;
    if rebuild {
        let violation: Option<(String, Option<i64>, String, i64)> =
            sqlx::query_as("PRAGMA foreign_key_check")
                .fetch_optional(&mut *transaction)
                .await?;
        if let Some((table, row_id, parent, _)) = violation {
            bail!("foreign key violation in {table}, row {row_id:?}, referencing {parent}");
        }
    }
    sqlx::query("INSERT INTO schema_version(version) VALUES ($1)")
        .bind(migration.version)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    Ok(())
}
