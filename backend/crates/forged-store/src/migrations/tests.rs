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

async fn verify_inbox_only_notification(store: &Store) -> Result<()> {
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

async fn verify_artifact_delivery(store: &Store) -> Result<()> {
    use crate::lfs_write::storage_query;
    use crate::{
        ArtifactFilter, CiRequestContext, NewCiDeployment, ReleaseNotes, RepoRead, VerifiedBuild,
    };
    store.migrate().await?;
    let actor_id = store
        .create_user(
            "publisher",
            "publisher@example.test",
            "canary-password",
            false,
            false,
        )
        .await?;
    let actor = store.release_actor(actor_id).await?.unwrap();
    let mut tx = store.begin_storage_transaction().await?;
    storage_query!(
        &mut tx,
        sqlx::query(
            "INSERT INTO repos(id,owner_id,name,created_at,updated_at) VALUES(1,$1,'project',$2,$2)"
        )
        .bind(actor_id)
        .bind(crate::catalog::now()),
        execute
    )?;
    for sql in [
        "INSERT INTO pipelines(id,repo_id,commit_sha,ref,status,created_at) VALUES(7,1,'abc123','refs/heads/main','success','2024-01-01T00:00:00Z')",
        "INSERT INTO jobs(id,pipeline_id,name,labels,status) VALUES(8,7,'build','self-hosted,linux,amd64','success')",
        "INSERT INTO ci_artifacts(id,pipeline_id,job_id,name,size_bytes,storage_path,created_at) VALUES(9,7,8,'bin',40,'7/8/bin','2024-01-01T00:00:00Z'),(10,7,8,'bin.sig',12,'7/8/bin.sig','2024-01-01T00:00:00Z')",
        "INSERT INTO environments(id,repo_id,name,require_approval,created_at,updated_at) VALUES(1,1,'test',1,'2024-01-01T00:00:00Z','2024-01-01T00:00:00Z')",
    ] {
        storage_query!(&mut tx, sqlx::query(sql), execute)?;
    }
    tx.commit().await?;
    let RepoRead::Allowed(repo) = store
        .read_repository("publisher", "project", Some(actor.id))
        .await?
    else {
        anyhow::bail!("missing repository")
    };
    let q = ArtifactFilter {
        branch: "main".into(),
        commit: "abc".into(),
        platform: "linux".into(),
        arch: "amd64".into(),
        successful: true,
        ..Default::default()
    };
    assert!(store.builds(2, &q).await?.is_empty());
    assert_eq!(store.builds(1, &q).await?.len(), 1);
    store
        .record_artifact_check(9, &"a".repeat(64), Some(10))
        .await?;
    let build = store.builds(1, &q).await?.pop().unwrap();
    assert_eq!(build.signature_id, Some(10));
    assert!(!build.verified_at.is_empty());
    let build = VerifiedBuild {
        artifact: build,
        signature: 10,
    };
    let password = store
        .local_password("publisher")
        .await?
        .unwrap()
        .verify(b"canary-password")
        .unwrap();
    let crate::PasswordLogin::Session(session) = store
        .begin_password_login(
            password,
            crate::LoginContext {
                ip: "127.0.0.1",
                user_agent: "forge",
            },
        )
        .await?
    else {
        anyhow::bail!("login failed")
    };
    let credential = crate::AccountCredential::BrowserSession(&session.token);
    let draft = store
        .publish_builds(
            &repo,
            &actor,
            credential,
            "v0.8.0",
            ReleaseNotes {
                name: "draft",
                body: "",
                is_draft: true,
                is_prerelease: true,
            },
            &[],
        )
        .await
        .unwrap();
    let saved = store
        .update_release(
            &repo,
            &actor,
            credential,
            &draft,
            ReleaseNotes {
                name: "release",
                body: "",
                is_draft: false,
                is_prerelease: true,
            },
            std::slice::from_ref(&build),
        )
        .await
        .unwrap();
    assert_eq!(
        store.release_builds(repo.id, saved.id).await?[&saved.id][0].signature_id,
        Some(10)
    );
    assert!(
        store
            .delete_release(&repo, &actor, credential, &saved)
            .await
            .is_ok()
    );
    assert_eq!(
        store
            .expired_ci_artifacts(jiff::Timestamp::now(), 0)
            .await?,
        vec![9, 10]
    );
    store.set_release_rule(&repo, &actor, "bin").await.unwrap();
    let now = jiff::Timestamp::now();
    store
        .request_tag_release(1, actor.id, "v0.9.0", "abc123", now)
        .await?;
    let req = store.due_tag_release().await?.unwrap();
    assert!(store.due_tag_release().await?.is_none());
    let notes = ReleaseNotes {
        name: "",
        body: "",
        is_draft: false,
        is_prerelease: true,
    };
    let rel = store
        .publish_tag(&repo, &actor, &req, notes, std::slice::from_ref(&build))
        .await
        .unwrap();
    let attached = store.release_builds(1, rel.id).await?;
    assert!(attached[&rel.id][0].retained);
    assert!(store.expired_ci_artifacts(now, 0).await?.is_empty());
    assert!(!store.retire_expired_ci_artifact(10, now).await?);
    let env = store.ci_environment(1, "test").await?.unwrap();
    let context = CiRequestContext {
        actor: &actor,
        ip: "",
        user_agent: "",
    };
    let deploy = NewCiDeployment {
        environment: &env,
        reference: "refs/heads/main",
        commit_sha: "abc123",
        description: "",
        log_url: "",
        build: Some(&build),
        rollback_of: None,
        expected_latest: Some(0),
    };
    let created = store
        .create_ci_deployment(&repo, &context, &deploy)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(created.state, "pending");
    assert_eq!(serde_json::to_value(&created)?["artifact_id"], 9);
    assert!(
        store
            .create_ci_deployment(&repo, &context, &deploy)
            .await
            .is_err()
    );
    store
        .resolve_ci_deployment_approval(&repo, &context, created.id, true)
        .await
        .unwrap()
        .unwrap();
    assert!(
        store
            .report_ci_deployment(&repo, &context, created.id, "success", "", Some("wrong"))
            .await
            .unwrap()
            .is_none()
    );
    store
        .report_ci_deployment(
            &repo,
            &context,
            created.id,
            "success",
            "",
            Some(&build.artifact.sha256),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(
        store
            .create_ci_deployment(&repo, &context, &deploy)
            .await
            .is_err()
    );
    let second = store
        .create_ci_deployment(
            &repo,
            &context,
            &NewCiDeployment {
                expected_latest: Some(created.id),
                ..deploy
            },
        )
        .await
        .unwrap()
        .unwrap();
    store
        .resolve_ci_deployment_approval(&repo, &context, second.id, false)
        .await
        .unwrap()
        .unwrap();
    let rollback = NewCiDeployment {
        expected_latest: Some(second.id),
        rollback_of: Some(second.id),
        ..deploy
    };
    assert!(
        store
            .create_ci_deployment(&repo, &context, &rollback)
            .await
            .is_err()
    );
    let restored = store
        .create_ci_deployment(
            &repo,
            &context,
            &NewCiDeployment {
                rollback_of: Some(created.id),
                ..rollback
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(restored.state, "pending");
    assert_eq!(serde_json::to_value(&restored)?["rollback_of"], created.id);
    let mut tx = store.begin_storage_transaction().await?;
    storage_query!(
        &mut tx,
        sqlx::query("DELETE FROM releases WHERE id=$1").bind(rel.id),
        execute
    )?;
    tx.commit().await?;
    assert!(!store.retire_expired_ci_artifact(9, now).await?);
    assert!(!store.retire_expired_ci_artifact(10, now).await?);
    Ok(())
}
