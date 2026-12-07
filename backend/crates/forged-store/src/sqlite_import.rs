use crate::migrations::{self, Migration, POSTGRES_SCHEMA_LOCK_KEY};
use crate::{Access, postgres};
use anyhow::{Context, Result, bail, ensure};
use futures_util::TryStreamExt;
use serde::Serialize;
use sqlx::sqlite::{SqliteConnectOptions, SqliteRow};
use sqlx::{
    AssertSqlSafe, ConnectOptions, Connection, PgConnection, Postgres, QueryBuilder, Row,
    SqliteConnection, TypeInfo, ValueRef,
};
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

#[derive(Serialize)]
pub struct ImportCounts {
    pub tables: usize,
    pub rows: i64,
}

struct Table {
    name: String,
    qualified: String,
    columns: Vec<Column>,
}

struct Column {
    name: String,
    sequence: String,
    kind: ColumnKind,
}

enum ColumnKind {
    Integer,
    BigInt,
    Double,
    Text,
    Bytes,
}

impl ColumnKind {
    fn from_postgres(name: &str) -> Result<Self> {
        Ok(match name {
            "int4" => Self::Integer,
            "int8" => Self::BigInt,
            "float8" => Self::Double,
            "citext" | "text" | "varchar" => Self::Text,
            "bytea" => Self::Bytes,
            _ => bail!("unsupported PostgreSQL import column type {name}"),
        })
    }
}

pub async fn import_sqlite(path: &Path, dsn: &str) -> Result<ImportCounts> {
    let migrations = migrations::files(true)?;
    let mut source = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .busy_timeout(Duration::from_secs(5))
        .connect()
        .await
        .context("open SQLite source")?;
    let mut source = source.begin().await?;
    verify_source(&mut source, &migrations).await?;

    let target = postgres::connect(dsn, Access::ReadWrite).await?;
    let mut target = target
        .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED, READ WRITE")
        .await?;
    prepare_target(&mut target, &migrations).await?;
    let tables = shared_tables(&mut source, &mut target).await?;
    let names = tables
        .iter()
        .map(|table| table.qualified.as_str())
        .collect::<Vec<_>>();
    // Table names come from the PostgreSQL catalog and are quoted as identifiers.
    sqlx::query(AssertSqlSafe(format!(
        "TRUNCATE TABLE {}",
        names.join(", ")
    )))
    .execute(&mut *target)
    .await
    .context("clear PostgreSQL bootstrap rows")?;
    sqlx::raw_sql(
        "ALTER TABLE audit_events DISABLE TRIGGER audit_sink_enqueue;
         ALTER TABLE repos DISABLE TRIGGER search_repo_change;
         ALTER TABLE users DISABLE TRIGGER search_user_change;
         ALTER TABLE orgs DISABLE TRIGGER reserve_org_namespace;
         ALTER TABLE users DISABLE TRIGGER reserve_user_namespace",
    )
    .execute(&mut *target)
    .await
    .context("pause derived data and namespace triggers during database import")?;
    let constraints = defer_constraints(&mut target).await?;
    let mut copied = Vec::with_capacity(tables.len());
    for table in &tables {
        copied.push(
            copy_table(&mut source, &mut target, table)
                .await
                .with_context(|| format!("copy table {}", table.name))?,
        );
    }
    sqlx::query("SET CONSTRAINTS ALL IMMEDIATE")
        .execute(&mut *target)
        .await
        .context("validate imported foreign keys")?;
    sqlx::raw_sql(
        "SELECT rebuild_entity_search(), rebuild_account_namespace_claims();
         ALTER TABLE audit_events ENABLE TRIGGER audit_sink_enqueue;
         ALTER TABLE repos ENABLE TRIGGER search_repo_change;
         ALTER TABLE users ENABLE TRIGGER search_user_change;
         ALTER TABLE orgs ENABLE TRIGGER reserve_org_namespace;
         ALTER TABLE users ENABLE TRIGGER reserve_user_namespace",
    )
    .execute(&mut *target)
    .await
    .context("rebuild derived indexes and restore triggers after database import")?;
    for statement in constraints {
        sqlx::query(AssertSqlSafe(format!("{statement} NOT DEFERRABLE")))
            .execute(&mut *target)
            .await?;
    }
    for (table, &count) in tables.iter().zip(&copied) {
        verify_table(&mut source, &mut target, table, count)
            .await
            .with_context(|| format!("verify table {}", table.name))?;
    }
    target.commit().await.context("commit PostgreSQL import")?;
    Ok(ImportCounts {
        tables: tables.len(),
        rows: copied.into_iter().sum(),
    })
}

async fn verify_source(source: &mut SqliteConnection, migrations: &[Migration]) -> Result<()> {
    let integrity: String = sqlx::query_scalar("PRAGMA quick_check(1)")
        .fetch_one(&mut *source)
        .await?;
    ensure!(
        integrity == "ok",
        "SQLite integrity check failed: {integrity}"
    );
    let versions: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM schema_version ORDER BY version")
            .fetch_all(source)
            .await
            .context("read source schema versions")?;
    migrations::verify_history(&versions, migrations)
        .context("check SQLite source schema history")?;
    ensure!(
        versions.len() == migrations.len(),
        "SQLite source schema differs from this Forge version"
    );
    Ok(())
}

async fn prepare_target(target: &mut PgConnection, migrations: &[Migration]) -> Result<()> {
    let locked: bool = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT pg_try_advisory_xact_lock({POSTGRES_SCHEMA_LOCK_KEY})"
    )))
    .fetch_one(&mut *target)
    .await?;
    ensure!(
        locked,
        "another migration is using the target PostgreSQL schema"
    );
    let empty: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (
            SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
            WHERE n.nspname = current_schema() AND c.relkind IN ('r','p','v','m','f','S')
        )",
    )
    .fetch_one(&mut *target)
    .await?;
    ensure!(empty, "target PostgreSQL schema must be empty");
    sqlx::query("CREATE TABLE schema_version (version INTEGER PRIMARY KEY)")
        .execute(&mut *target)
        .await?;
    for migration in migrations {
        migrations::apply_postgres(target, migration)
            .await
            .with_context(|| format!("initialize target schema at {}", migration.name))?;
    }
    Ok(())
}

async fn shared_tables(
    source: &mut SqliteConnection,
    target: &mut PgConnection,
) -> Result<Vec<Table>> {
    let mut source_tables: BTreeSet<String> = sqlx::query_scalar(
        "SELECT name FROM pragma_table_list
         WHERE schema = 'main' AND type IN ('table','virtual')
           AND substr(name,1,7) <> 'sqlite_' AND name NOT IN ('schema_version', 'entity_index')",
    )
    .fetch_all(source)
    .await?
    .into_iter()
    .collect();
    let metadata: Vec<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT c.table_schema::text, c.table_name::text, c.column_name::text, c.udt_name::text,
            COALESCE(pg_get_serial_sequence(format('%I.%I', c.table_schema, c.table_name), c.column_name), '')
         FROM information_schema.columns c JOIN information_schema.tables t
           ON (c.table_catalog, c.table_schema, c.table_name) = (t.table_catalog, t.table_schema, t.table_name)
         WHERE c.table_schema = current_schema()
           AND c.table_name NOT IN ('schema_version', 'entity_index', 'account_namespace_claims')
           AND t.table_type = 'BASE TABLE' AND c.is_generated = 'NEVER'
         ORDER BY c.table_name, c.ordinal_position",
    ).fetch_all(target).await?;
    let mut tables: Vec<Table> = Vec::new();
    for (schema, name, column, kind, sequence) in metadata {
        let column = Column {
            name: column,
            sequence,
            kind: ColumnKind::from_postgres(&kind)?,
        };
        if let Some(table) = tables.last_mut().filter(|table| table.name == name) {
            table.columns.push(column);
            continue;
        }
        ensure!(
            source_tables.remove(&name),
            "SQLite table {name:?} is absent"
        );
        tables.push(Table {
            qualified: format!("{}.{}", quote(&schema), quote(&name)),
            name,
            columns: vec![column],
        });
    }
    ensure!(
        source_tables.is_empty(),
        "no PostgreSQL equivalents for {source_tables:?}"
    );
    ensure!(!tables.is_empty(), "no tables to import");
    Ok(tables)
}

async fn defer_constraints(target: &mut PgConnection) -> Result<Vec<String>> {
    let constraints: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT n.nspname::text, r.relname::text, c.conname::text
         FROM pg_constraint c JOIN pg_class r ON r.oid = c.conrelid
         JOIN pg_namespace n ON n.oid = r.relnamespace
         WHERE n.nspname = current_schema() AND c.contype = 'f' AND NOT c.condeferrable",
    )
    .fetch_all(&mut *target)
    .await?;
    let mut statements = Vec::with_capacity(constraints.len());
    for (schema, table, name) in constraints {
        let statement = format!(
            "ALTER TABLE {}.{} ALTER CONSTRAINT {}",
            quote(&schema),
            quote(&table),
            quote(&name)
        );
        sqlx::query(AssertSqlSafe(format!(
            "{statement} DEFERRABLE INITIALLY IMMEDIATE"
        )))
        .execute(&mut *target)
        .await?;
        statements.push(statement);
    }
    sqlx::query("SET CONSTRAINTS ALL DEFERRED")
        .execute(target)
        .await?;
    Ok(statements)
}

async fn copy_table(
    source: &mut SqliteConnection,
    target: &mut PgConnection,
    table: &Table,
) -> Result<i64> {
    let available: BTreeSet<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_xinfo($1) WHERE hidden = 0")
            .bind(&table.name)
            .fetch_all(&mut *source)
            .await?
            .into_iter()
            .collect();
    let required: BTreeSet<String> = table
        .columns
        .iter()
        .map(|column| column.name.clone())
        .collect();
    ensure!(available == required, "source and target columns differ");
    let columns = table
        .columns
        .iter()
        .map(|column| quote(&column.name))
        .collect::<Vec<_>>()
        .join(", ");
    let select = format!("SELECT {columns} FROM {}", quote(&table.name));
    let mut rows = sqlx::query(AssertSqlSafe(select)).fetch(source);
    let mut insert = QueryBuilder::<Postgres>::new(format!(
        "INSERT INTO {} ({columns}) VALUES ",
        table.qualified,
    ));
    let batch_limit = 128.min(32_000 / table.columns.len());
    ensure!(batch_limit > 0, "too many columns for an import batch");
    let mut batch = 0;
    let mut count = 0;
    while let Some(row) = rows.try_next().await? {
        if batch > 0 {
            insert.push(", ");
        }
        append_row(&mut insert, &row, table)?;
        batch += 1;
        if batch == batch_limit {
            count += insert
                .build()
                .persistent(false)
                .execute(&mut *target)
                .await?
                .rows_affected() as i64;
            insert.reset();
            batch = 0;
        }
    }
    if batch > 0 {
        count += insert
            .build()
            .persistent(false)
            .execute(&mut *target)
            .await?
            .rows_affected() as i64;
    }
    Ok(count)
}

fn append_row(insert: &mut QueryBuilder<Postgres>, row: &SqliteRow, table: &Table) -> Result<()> {
    insert.push("(");
    let mut cells = insert.separated(", ");
    for (index, column) in table.columns.iter().enumerate() {
        let raw = row.try_get_raw(index)?;
        if raw.is_null() {
            cells.push("NULL");
        } else {
            match (&column.kind, raw.type_info().name()) {
                (ColumnKind::Integer, "INTEGER" | "BOOLEAN") => {
                    let integer: i64 = row.try_get(index)?;
                    cells.push_bind(i32::try_from(integer).with_context(|| {
                        format!(
                            "value exceeds PostgreSQL integer range in column {}",
                            column.name
                        )
                    })?);
                }
                (ColumnKind::BigInt, "INTEGER" | "BOOLEAN") => {
                    cells.push_bind(row.try_get::<i64, _>(index)?);
                }
                (ColumnKind::Double, "REAL") => {
                    cells.push_bind(row.try_get::<f64, _>(index)?);
                }
                (ColumnKind::Double, "INTEGER") => {
                    let integer: i64 = row.try_get(index)?;
                    let double = integer as f64;
                    ensure!(
                        double as i128 == i128::from(integer),
                        "SQLite integer cannot be copied exactly into double column {}",
                        column.name,
                    );
                    cells.push_bind(double);
                }
                (ColumnKind::Text, "TEXT") => {
                    cells.push_bind(row.try_get::<String, _>(index)?);
                }
                (ColumnKind::Bytes, "BLOB") => {
                    cells.push_bind(row.try_get::<Vec<u8>, _>(index)?);
                }
                (_, kind) => bail!(
                    "incompatible SQLite value type {kind} for column {}",
                    column.name
                ),
            }
        }
    }
    cells.push_unseparated(")");
    Ok(())
}

async fn verify_table(
    source: &mut SqliteConnection,
    target: &mut PgConnection,
    table: &Table,
    count: i64,
) -> Result<()> {
    let original: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {}",
        quote(&table.name)
    )))
    .fetch_one(&mut *source)
    .await?;
    let imported: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {}",
        table.qualified
    )))
    .fetch_one(&mut *target)
    .await?;
    ensure!(
        count == original && count == imported,
        "row counts differ: SQLite {original}, copied {count}, PostgreSQL {imported}"
    );
    for column in table
        .columns
        .iter()
        .filter(|column| !column.sequence.is_empty())
    {
        let old: i64 = sqlx::query_scalar(
            "SELECT COALESCE((SELECT seq FROM sqlite_sequence WHERE name = $1), 0)",
        )
        .bind(&table.name)
        .fetch_one(&mut *source)
        .await?;
        let sql = format!(
            "SELECT CAST(COALESCE(MAX({}),0) AS BIGINT) FROM {}",
            quote(&column.name),
            table.qualified
        );
        let new: i64 = sqlx::query_scalar(AssertSqlSafe(sql))
            .fetch_one(&mut *target)
            .await?;
        let high_water = old.max(new);
        sqlx::query("SELECT setval($1::text::regclass, $2, $3)")
            .bind(&column.sequence)
            .bind(high_water.max(1))
            .bind(high_water > 0)
            .execute(&mut *target)
            .await?;
    }
    Ok(())
}

fn quote(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}
