use super::*;

mod postgres;
mod sqlite;

fn versions(postgres: bool) -> Result<Vec<i64>> {
    Ok(files(postgres)?
        .into_iter()
        .map(|migration| migration.version)
        .collect())
}

async fn check_schema(store: &Store, expected: &[i64]) -> Result<()> {
    let status = store.schema_status().await?;
    ensure!(
        status.applied == expected,
        "unexpected applied versions: {:?}",
        status.applied
    );
    ensure!(
        status.pending.is_empty(),
        "pending versions: {:?}",
        status.pending
    );
    ensure!(
        status.unknown.is_empty(),
        "unknown versions: {:?}",
        status.unknown
    );
    Ok(())
}

#[test]
fn postgres_and_sqlite_ship_the_same_migration_versions() -> Result<()> {
    let sqlite = versions(false)?;
    assert_eq!(versions(true)?, sqlite);
    let historical: Vec<_> = (1..=77).collect();
    assert!(
        sqlite.starts_with(&historical),
        "embedded migration history changed"
    );
    Ok(())
}
