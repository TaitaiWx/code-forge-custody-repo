use super::*;
use crate::{Access, Database, PipelineControlError, RepoRead};
use tempfile::TempDir;

async fn setup(dir: &TempDir) -> Result<(Store, Identity, ReadableRepository, ReadableRepository)> {
    let store = Store::open(
        &Database::Sqlite(dir.path().join("tracking.db")),
        Access::ReadWrite,
    )
    .await?;
    store.migrate().await?;
    let Pool::Sqlite(pool) = &store.pool else {
        unreachable!()
    };
    sqlx::raw_sql(
        "INSERT INTO users(id,username,email,password_hash,created_at,updated_at) VALUES
            (1,'owner','one@example.test','hash','t','t'),(2,'writer','two@example.test','hash','t','t');
        INSERT INTO sessions(token,user_id,created_at,expires_at) VALUES
            ('first',1,'t','2099-01-01T00:00:00Z'),('second',2,'t','2099-01-01T00:00:00Z');
        INSERT INTO repos(id,owner_id,name,is_private,created_at,updated_at) VALUES
            (1,1,'main',0,'t','t'),(2,1,'restricted',1,'t','t');
        INSERT INTO repo_collaborators(repo_id,user_id,perm,created_at) VALUES (1,2,'write','t');
        INSERT INTO issues(repo_id,number,title,state,author_id,created_at,updated_at) VALUES
            (1,1,'Shared','closed',1,'t','t'), (2,1,'Private','open',1,'t','t');"
    ).execute(pool).await?;
    let actor = store.identity_for_session("first").await?.unwrap();
    let RepoRead::Allowed(main) = store.read_repository("owner", "main", Some(1)).await? else {
        panic!()
    };
    let RepoRead::Allowed(restricted) = store
        .read_repository("owner", "restricted", Some(1))
        .await?
    else {
        panic!()
    };
    Ok((store, actor, main, restricted))
}

fn session() -> AccountCredential<'static> {
    AccountCredential::BrowserSession("first")
}

#[tokio::test]
async fn epic_progress_and_time_follow_current_repository_visibility() -> Result<()> {
    let dir = TempDir::new()?;
    let (store, actor, main, restricted) = setup(&dir).await?;
    let epic_id = store
        .create_epic(&main, &actor, session(), "Release")
        .await
        .unwrap();
    let filter = || ReportFilter {
        epic_id: Some(epic_id),
        ..Default::default()
    };
    let day = "2026-01-05".parse()?;
    for (repo, minutes) in [(&main, 30), (&restricted, 90)] {
        for _ in 0..2 {
            store
                .set_epic_issue(
                    &main,
                    &actor,
                    session(),
                    EpicIssue {
                        epic_id,
                        repository: repo,
                        number: 1,
                        linked: true,
                    },
                )
                .await
                .unwrap();
        }
        for change in [
            TimeChange::Estimate(minutes * 2),
            TimeChange::Log {
                minutes,
                worked_on: day,
                note: "Review",
            },
        ] {
            store
                .change_issue_time(repo, &actor, session(), 1, change)
                .await
                .unwrap();
        }
    }
    let report = store.time_report(1, 1, filter()).await.unwrap();
    assert_eq!(
        (
            report.issue_count,
            report.closed_count,
            report.estimate_minutes,
            report.spent_minutes
        ),
        (2, 1, 240, 120)
    );
    assert_eq!(report.contributors[0].spent_minutes, 120);
    let hidden = store.time_report(1, 2, filter()).await.unwrap();
    assert_eq!(
        (
            hidden.issue_count,
            hidden.closed_count,
            hidden.estimate_minutes,
            hidden.spent_minutes
        ),
        (1, 1, 60, 30)
    );
    assert_eq!(hidden.issues.len(), 1);
    assert_eq!(hidden.issues[0].title, "Shared");
    assert_eq!(hidden.contributors[0].spent_minutes, 30);
    assert!(store.issue_time(2, 2, 1).await?.is_none());
    let reverse = store
        .create_epic(&restricted, &actor, session(), "Private epic")
        .await
        .unwrap();
    store
        .set_epic_issue(
            &restricted,
            &actor,
            session(),
            EpicIssue {
                epic_id: reverse,
                repository: &main,
                number: 1,
                linked: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(store.issue_time(1, 1, 1).await?.unwrap().epics.len(), 2);
    assert_eq!(store.issue_time(1, 2, 1).await?.unwrap().epics.len(), 1);
    assert!(matches!(
        store
            .time_report(
                1,
                2,
                ReportFilter {
                    epic_id: Some(reverse),
                    ..Default::default()
                }
            )
            .await,
        Err(Error::NotFound(_))
    ));
    let writer = store.identity_for_session("second").await?.unwrap();
    let unlink = || EpicIssue {
        epic_id,
        repository: &restricted,
        number: 1,
        linked: false,
    };
    assert!(matches!(
        store
            .set_epic_issue(
                &main,
                &writer,
                AccountCredential::BrowserSession("second"),
                unlink()
            )
            .await,
        Err(Error::Repository(PipelineControlError::Forbidden))
    ));
    let Pool::Sqlite(pool) = &store.pool else {
        unreachable!()
    };
    sqlx::query(
        "INSERT INTO repo_collaborators(repo_id,user_id,perm,created_at) VALUES (2,2,'read','t')",
    )
    .execute(pool)
    .await?;
    assert_eq!(
        store
            .time_report(1, 2, filter())
            .await
            .unwrap()
            .spent_minutes,
        120
    );
    assert!(matches!(
        store
            .set_epic_issue(
                &main,
                &writer,
                AccountCredential::BrowserSession("second"),
                unlink()
            )
            .await,
        Err(Error::Repository(PipelineControlError::Forbidden))
    ));
    store
        .set_epic_issue(&main, &actor, session(), unlink())
        .await
        .unwrap();
    assert_eq!(
        store
            .time_report(1, 1, filter())
            .await
            .unwrap()
            .spent_minutes,
        30
    );
    Ok(())
}

#[tokio::test]
async fn logged_time_is_date_filtered_and_only_removable_by_its_author() -> Result<()> {
    let dir = TempDir::new()?;
    let (store, actor, main, _) = setup(&dir).await?;
    let log = |minutes, worked_on| TimeChange::Log {
        minutes,
        worked_on,
        note: "Testing",
    };
    let day = "2026-03-12".parse()?;
    for change in [TimeChange::Estimate(-1), log(0, day), log(1441, day)] {
        assert!(matches!(
            store
                .change_issue_time(&main, &actor, session(), 1, change)
                .await,
            Err(Error::Invalid(_))
        ));
    }
    for change in [
        TimeChange::Estimate(100),
        log(20, day),
        log(40, "2026-03-15".parse()?),
    ] {
        store
            .change_issue_time(&main, &actor, session(), 1, change)
            .await
            .unwrap();
    }
    let report = store
        .time_report(
            1,
            1,
            ReportFilter {
                from: Some(day),
                until: Some(day),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (
            report.estimate_minutes,
            report.spent_minutes,
            report.issues[0].spent_minutes
        ),
        (100, 20, 20)
    );
    let time = store.issue_time(1, 1, 1).await?.unwrap();
    assert_eq!(time.spent_minutes, 60);
    let id = time.entries[0].id;
    let writer = store.identity_for_session("second").await?.unwrap();
    assert!(matches!(
        store
            .change_issue_time(
                &main,
                &writer,
                AccountCredential::BrowserSession("second"),
                1,
                TimeChange::Remove(id)
            )
            .await,
        Err(Error::NotFound(_))
    ));
    store
        .change_issue_time(&main, &actor, session(), 1, TimeChange::Remove(id))
        .await
        .unwrap();
    assert_eq!(store.issue_time(1, 1, 1).await?.unwrap().spent_minutes, 20);
    let Pool::Sqlite(pool) = &store.pool else {
        unreachable!()
    };
    sqlx::query("UPDATE repos SET is_archived=1 WHERE id=1")
        .execute(pool)
        .await?;
    assert!(matches!(
        store
            .change_issue_time(&main, &actor, session(), 1, log(10, day))
            .await,
        Err(Error::Repository(PipelineControlError::Forbidden))
    ));
    Ok(())
}
