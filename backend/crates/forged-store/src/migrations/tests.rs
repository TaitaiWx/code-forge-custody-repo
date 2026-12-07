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
fn postgres_and_sqlite_ship_matching_named_migrations() -> Result<()> {
    let sqlite = files(false)?;
    let postgres = files(true)?;
    assert!(
        sqlite
            .iter()
            .map(|migration| &migration.name)
            .eq(postgres.iter().map(|migration| &migration.name)),
        "SQLite and PostgreSQL migration filenames differ"
    );
    assert_eq!(
        sqlite.first().map(|migration| migration.name.as_str()),
        Some("0081_initial_schema.sql"),
        "first release migration changed"
    );
    for migration in sqlite {
        let (_, description) = migration
            .name
            .split_once('_')
            .context("migration name must include a description")?;
        let round_name = description
            .trim_end_matches(".sql")
            .to_ascii_lowercase()
            .strip_prefix("round")
            .is_some_and(|suffix| {
                suffix
                    .trim_start_matches(['_', '-'])
                    .bytes()
                    .all(|byte| byte.is_ascii_digit())
            });
        ensure!(
            !round_name,
            "{} must describe its database changes rather than a development round",
            migration.name
        );
    }
    Ok(())
}
