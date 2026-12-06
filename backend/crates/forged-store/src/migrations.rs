use crate::{Pool, Store, postgres::PostgresPool};
use anyhow::{Context, Result, bail, ensure};
use include_dir::{Dir, include_dir};
use serde::Serialize;
use sqlx::{AssertSqlSafe, Connection, PgConnection, SqliteConnection, SqlitePool};
use std::collections::BTreeSet;

#[cfg(test)]
mod tests;

static MIGRATIONS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/../../../resources/migrations");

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
    let dir = if postgres {
        MIGRATIONS
            .get_dir("postgres")
            .context("PostgreSQL migrations missing from build")?
    } else {
        &MIGRATIONS
    };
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
    ensure!(!migrations.is_empty(), "empty migration set");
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

fn verify_history(applied: &[i64], migrations: &[Migration]) -> Result<()> {
    for version in applied {
        ensure!(
            migrations
                .binary_search_by_key(version, |entry| entry.version)
                .is_ok(),
            "schema includes migration {version}, which this version of forged does not recognize",
        );
    }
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
    for migration in &migrations {
        if applied.binary_search(&migration.version).is_err() {
            apply_postgres(&mut transaction, migration)
                .await
                .with_context(|| format!("apply {}", migration.name))?;
        }
    }
    transaction.commit().await?;
    Ok(())
}

pub(crate) async fn check_postgres_schema(connection: &mut PgConnection) -> Result<()> {
    let applied: Vec<i64> = sqlx::query_scalar(SELECT_VERSIONS)
        .fetch_all(connection)
        .await?;
    ensure!(
        files(true)?
            .into_iter()
            .map(|migration| migration.version)
            .eq(applied),
        "PostgreSQL endpoint schema must match this Forge build"
    );
    Ok(())
}

pub(crate) async fn apply_postgres(
    connection: &mut PgConnection,
    migration: &Migration,
) -> Result<()> {
    if migration.version == 40 {
        let query = duplicate_names("LOWER(r.name COLLATE \"C\")");
        let collision: Option<(String, String)> = sqlx::query_as(query)
            .fetch_optional(&mut *connection)
            .await?;
        check_duplicate(collision)?;
    }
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
    sqlx::query(CREATE_VERSIONS)
        .execute(&mut connection)
        .await?;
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
    let applied: Vec<i64> = sqlx::query_scalar(SELECT_VERSIONS)
        .fetch_all(&mut *transaction)
        .await?;
    verify_history(&applied, migrations)?;
    if applied.binary_search(&migration.version).is_ok() {
        transaction.commit().await?;
        return Ok(());
    }
    if migration.version == 40 {
        let query = duplicate_names("LOWER(r.name)");
        let collision = sqlx::query_as(query)
            .fetch_optional(&mut *transaction)
            .await?;
        check_duplicate(collision)?;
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

fn duplicate_names(folded: &'static str) -> AssertSqlSafe<String> {
    AssertSqlSafe(format!(
        "SELECT CAST(COALESCE(o.name, u.username) AS TEXT), MIN(r.name)
         FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
         GROUP BY r.org_id, CASE WHEN r.org_id IS NULL THEN r.owner_id END,
                  COALESCE(o.name, u.username), {folded}
         HAVING COUNT(*) > 1 ORDER BY 1, 2 LIMIT 1"
    ))
}

fn check_duplicate(collision: Option<(String, String)>) -> Result<()> {
    if let Some((namespace, name)) = collision {
        bail!("duplicate repository {name:?} in namespace {namespace:?}");
    }
    Ok(())
}
