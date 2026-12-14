use super::*;
use crate::{Access, Database};
use sqlx::AssertSqlSafe;
use url::Url;

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn postgres_concurrent_startup_applies_schema_once() -> Result<()> {
    with_schema(async |dsn| {
        let (first, second) = tokio::try_join!(
            Store::open(&dsn, Access::ReadWrite),
            Store::open(&dsn, Access::ReadWrite),
        )?;
        let Pool::Postgres(pool) = &first.pool else {
            unreachable!("expected a PostgreSQL store");
        };
        let citext_present: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_catalog.pg_extension WHERE extname = 'citext')",
        )
        .fetch_one(pool)
        .await?;
        ensure!(
            !citext_present,
            "use a disposable PostgreSQL database without citext preinstalled"
        );
        let expected = versions(true)?;
        ensure!(
            first.schema_status().await?.pending == expected,
            "fresh migration schema has unexpected pending versions"
        );
        tokio::try_join!(first.migrate(), second.migrate())?;
        check_schema(&first, &expected).await?;
        let canary_id = first
            .create_user(
                "canary",
                "canary@example.test",
                "canary-password",
                false,
                false,
            )
            .await?;
        ensure!(canary_id == 1, "unexpected first account");
        sqlx::raw_sql(WATCHED_PIPELINE).execute(pool).await?;
        check_pipeline_notification(&first).await?;
        second.migrate().await?;
        check_schema(&second, &expected).await?;
        let users = second.users().await?;
        ensure!(
            matches!(users.as_slice(), [user] if user.id == canary_id && user.username == "canary"),
            "re-migration lost the canary user"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn postgres_refuses_unsupported_and_unversioned_schemas() -> Result<()> {
    with_schema(async |dsn| {
        let store = Store::open(&dsn, Access::ReadWrite).await?;
        let Pool::Postgres(pool) = &store.pool else {
            unreachable!("expected a PostgreSQL store");
        };
        sqlx::raw_sql("CREATE TABLE users (username TEXT); INSERT INTO users VALUES ('canary')")
            .execute(pool)
            .await?;

        let error = store
            .migrate()
            .await
            .err()
            .context("migration accepted an unversioned schema")?;
        ensure!(
            format!("{error:#}").contains("empty PostgreSQL schema"),
            "{error:#}"
        );
        let ledger_exists: bool =
            sqlx::query_scalar("SELECT to_regclass('schema_version') IS NOT NULL")
                .fetch_one(pool)
                .await?;
        ensure!(!ledger_exists, "refused initialization created a ledger");

        sqlx::raw_sql(
            "CREATE TABLE schema_version (version INTEGER PRIMARY KEY);
             INSERT INTO schema_version VALUES (81);",
        )
        .execute(pool)
        .await?;
        let error = store
            .migrate()
            .await
            .err()
            .context("migration accepted an unknown schema version")?;
        ensure!(
            format!("{error:#}").contains("does not recognize"),
            "{error:#}"
        );
        ensure!(
            store.schema_status().await?.applied == [81],
            "refused migration changed the ledger"
        );
        let username: String = sqlx::query_scalar("SELECT username FROM users")
            .fetch_one(pool)
            .await?;
        ensure!(username == "canary", "refused migration changed user data");
        Ok(())
    })
    .await
}

async fn with_schema(test: impl AsyncFnOnce(Database) -> Result<()>) -> Result<()> {
    let dsn = std::env::var("FORGED_TEST_POSTGRES_URL")
        .context("set FORGED_TEST_POSTGRES_URL for the disposable migration database")?;
    let mut scoped = Url::parse(&dsn)?;
    ensure!(
        !scoped.query_pairs().any(|(key, _)| {
            matches!(
                key.as_ref(),
                "search_path" | "default_transaction_isolation"
            )
        }),
        "migration tests set search_path and default_transaction_isolation"
    );
    let mut admin = PgConnection::connect(&dsn).await?;
    // citext belongs to the database. Hold the test session lock until DROP SCHEMA
    // removes it, while allowing concurrent migrations within the same test.
    sqlx::query("SELECT pg_advisory_lock(hashtextextended('forged.migration_tests.citext', 0))")
        .execute(&mut admin)
        .await?;
    let mut entropy = [0u8; 12];
    getrandom::fill(&mut entropy)
        .map_err(|error| anyhow::anyhow!("generate disposable schema name: {error}"))?;
    let schema = format!("forge_migration_{}", hex::encode(entropy));
    sqlx::query(AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&mut admin)
        .await?;
    // Keep the tables and extension in the disposable schema.
    scoped
        .query_pairs_mut()
        .append_pair("search_path", &schema)
        .append_pair("default_transaction_isolation", "repeatable read");
    let outcome = test(Database::Postgres(scoped.into())).await;
    let cleanup = sqlx::query(AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&mut admin)
        .await;
    match (outcome, cleanup) {
        (Err(test), Err(cleanup)) => {
            Err(test.context(format!("disposable schema cleanup also failed: {cleanup}")))
        }
        (outcome, cleanup) => outcome.and(
            cleanup
                .context("remove disposable migration schema")
                .map(|_| ()),
        ),
    }
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn notification_delivery_does_not_replay_old_inbox_entries() -> Result<()> {
    with_schema(async |dsn| {
        let store = Store::open(&dsn, Access::ReadWrite).await?;
        let Pool::Postgres(pool) = &store.pool else {
            unreachable!()
        };
        let mut tx = pool.begin().await?;
        sqlx::query(CREATE_VERSIONS).execute(&mut *tx).await?;
        for migration in &files(true)?[..2] {
            apply_postgres(&mut tx, migration).await?;
        }
        tx.commit().await?;
        verify_inbox_upgrade(&store).await
    })
    .await
}
