use super::*;
use crate::{Access, Database};
use sqlx::AssertSqlSafe;
use url::Url;

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn postgres_concurrent_startup_applies_schema_once() -> Result<()> {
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
        "migration fixture manages search_path and default_transaction_isolation"
    );
    let mut admin = PgConnection::connect(&dsn).await?;
    let citext_present: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM pg_catalog.pg_extension WHERE extname = 'citext')",
    )
    .fetch_one(&mut admin)
    .await?;
    ensure!(
        !citext_present,
        "use a disposable PostgreSQL database without citext preinstalled"
    );

    let mut entropy = [0u8; 12];
    getrandom::fill(&mut entropy)
        .map_err(|error| anyhow::anyhow!("generate fixture schema: {error}"))?;
    let schema = format!("forge_migration_{}", hex::encode(entropy));
    sqlx::query(AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&mut admin)
        .await?;
    // Keep the fixture's tables and extension outside every existing schema.
    scoped
        .query_pairs_mut()
        .append_pair("search_path", &schema)
        .append_pair("default_transaction_isolation", "repeatable read");
    let outcome = async {
        let database = Database::Postgres(scoped.into());
        let (first, second) = tokio::try_join!(
            Store::open(&database, Access::ReadWrite),
            Store::open(&database, Access::ReadWrite),
        )?;
        let expected = versions(true)?;
        ensure!(
            first.schema_status().await?.pending == expected,
            "fixture is not fresh"
        );
        tokio::try_join!(first.migrate(), second.migrate())?;
        check_schema(&first, &expected).await?;
        let canary_id = first
            .create_user(
                "canary",
                "canary@example.test",
                "fixture-password",
                false,
                false,
            )
            .await?;
        second.migrate().await?;
        check_schema(&second, &expected).await?;
        let users = second.users().await?;
        ensure!(
            matches!(users.as_slice(), [user] if user.id == canary_id && user.username == "canary"),
            "re-migration lost the canary user"
        );
        Ok::<(), anyhow::Error>(())
    }
    .await;
    let cleanup = sqlx::query(AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&mut admin)
        .await;
    match (outcome, cleanup) {
        (Err(test), Err(cleanup)) => {
            Err(test.context(format!("fixture schema cleanup also failed: {cleanup}")))
        }
        (outcome, cleanup) => outcome.and(
            cleanup
                .context("remove migration fixture schema")
                .map(|_| ()),
        ),
    }
}
