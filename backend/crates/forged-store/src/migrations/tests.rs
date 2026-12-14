use super::*;
use crate::lfs_write::UploadTransaction;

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
        Some("0001_initial_schema.sql"),
        "schema baseline changed"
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

const WATCHED_PIPELINE: &str = "UPDATE users SET email_verified_at=created_at;
        INSERT INTO repos (id,owner_id,name,created_at,updated_at) VALUES (1,1,'project','t','t');
        INSERT INTO watches(user_id,repo_id,created_at) VALUES(1,1,'t');
        INSERT INTO pipelines(id,repo_id,commit_sha,ref,status,created_at) VALUES(7,1,'sha','main','failure','t');";
async fn check_pipeline_notification(store: &Store) -> Result<()> {
    let mut tx = store.begin_storage_transaction().await?;
    let at = crate::catalog::now();
    crate::notifications::Event::Pipeline
        .notify(&mut tx, 7, 0, &at)
        .await?;
    tx.commit().await?;
    let pending = store
        .claim_notification_mail(jiff::Timestamp::now())
        .await?;
    assert_eq!(pending.len(), 1);
    let (_, summary, path) = store
        .notification_mail_payload(&pending[0])
        .await?
        .pop()
        .unwrap();
    assert!(summary.contains("failure"));
    assert_eq!(path, "/canary/project/pipelines/7");
    store
        .finish_notification_mail(&pending[0], crate::MailOutcome::Sent)
        .await?;
    let mut tx = store.begin_storage_transaction().await?;
    crate::lfs_write::storage_query!(
        &mut tx,
        sqlx::query(
            "INSERT INTO notif_prefs(user_id,digest_cadence,updated_at) VALUES(1,'weekly',$1)"
        )
        .bind(&at),
        execute
    )?;
    for _ in 0..2 {
        crate::notifications::Event::Pipeline
            .notify(&mut tx, 7, 0, &at)
            .await?;
    }
    tx.commit().await?;
    let now = jiff::Timestamp::now();
    assert!(store.claim_notification_mail(now).await?.is_empty());
    let due = now + jiff::SignedDuration::from_hours(24 * 7);
    let batch = store.claim_notification_mail(due).await?;
    assert_eq!(batch.len(), 1);
    assert!(store.claim_notification_mail(due).await?.is_empty());
    let items = store.notification_mail_payload(&batch[0]).await?;
    assert_eq!(items.len(), 2);
    store
        .finish_notification_mail(&batch[0], crate::MailOutcome::Sent)
        .await?;
    assert!(store.claim_notification_mail(due).await?.is_empty());
    Ok(())
}

async fn verify_inbox_upgrade(store: &Store) -> Result<()> {
    let user = store
        .create_user(
            "inbox",
            "inbox@example.test",
            "canary-password",
            false,
            false,
        )
        .await?;
    let mut tx = store.begin_storage_transaction().await?;
    crate::lfs_write::storage_query!(&mut tx,sqlx::query(
        "INSERT INTO notifications(user_id,kind,summary,created_at) VALUES($1,'mention','prior',$2)"
    ).bind(user).bind(crate::catalog::now()),execute)?;
    tx.commit().await?;
    assert_eq!(store.schema_status().await?.applied, [1, 2]);
    store.migrate().await?;
    check_schema(store, &versions(matches!(store.pool, Pool::Postgres(_)))?).await?;
    assert_eq!(store.unread_notification_count(user).await?, 1);
    assert!(
        store
            .claim_notification_mail(jiff::Timestamp::now())
            .await?
            .is_empty()
    );
    Ok(())
}
