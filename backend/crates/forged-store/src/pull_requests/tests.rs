use super::*;
use crate::{
    Access, Database, LoginContext, NewRepository, PasswordLogin, PendingPushJob,
    PendingPushWorkflow, RepositoryKey, WorkflowPlan,
};
use std::time::Duration;

async fn verify_policy_reads(store: &Store, repo_id: i64, id: i64) -> Result<()> {
    let policy = store.push_policy_repository(repo_id, id).await?.unwrap();
    assert!(policy.can_write);
    let tip = "1".repeat(40);
    let zero = "0".repeat(40);
    let refs = ["refs/heads/change", "refs/tags/build"];
    let rules = store
        .check_push_refs(
            &policy,
            None,
            refs.into_iter()
                .map(|name| (name, zero.as_str(), tip.as_str())),
        )
        .await?;
    assert_eq!(rules.len(), refs.len());
    assert!(store.identity_for_ssh_key("unknown").await?.is_none());
    Ok::<_, anyhow::Error>(())
}

#[tokio::test]
async fn sqlite_pull_request_lifecycle() -> Result<()> {
    let dir = tempfile::tempdir()?;
    verify_pull_request_lifecycle(Database::Sqlite(dir.path().join("forge.db"))).await
}

pub(crate) async fn verify_pull_request_lifecycle(database: Database) -> Result<()> {
    let store = Store::open(&database, Access::ReadWrite).await?;
    store.migrate().await?;
    let id = store
        .create_user(
            "owner",
            "owner@example.test",
            "owner-password",
            false,
            false,
        )
        .await?;
    let password = store
        .local_password("owner")
        .await?
        .unwrap()
        .verify(b"owner-password")
        .unwrap();
    let request = LoginContext {
        ip: "127.0.0.1",
        user_agent: "forge",
    };
    let PasswordLogin::Session(session) = store.begin_password_login(password, request).await?
    else {
        anyhow::bail!("owner login failed")
    };
    let credential = || AccountCredential::BrowserSession(&session.token);
    let actor = &session.identity;
    let repo = store
        .begin_repository_creation(
            id,
            credential(),
            NewRepository {
                name: "project",
                namespace: "",
                description: "",
                private: Some(true),
                request,
            },
            false,
        )
        .await
        .unwrap()
        .commit()
        .await?;
    assert!(matches!(
        store.recheck_repository(&repo, None).await?,
        crate::RepoRead::Unauthenticated
    ));
    let other = store
        .create_user(
            "reader",
            "reader@example.test",
            "another-password",
            false,
            false,
        )
        .await?;
    let generate_token = || {
        format!(
            "{}{}",
            crate::PERSONAL_ACCESS_TOKEN_PREFIX,
            hex::encode(getrandom::u64().unwrap().to_be_bytes())
        )
    };
    let (token, second, unused, unknown) = (
        generate_token(),
        generate_token(),
        generate_token(),
        generate_token(),
    );
    for (name, secret) in [("reader", &token), ("second", &second), ("unused", &unused)] {
        store
            .create_personal_access_token(
                id,
                name,
                crate::TokenScopes::parse("repo").unwrap(),
                None,
                secret,
                &session.token,
            )
            .await?
            .unwrap();
    }
    let connections = match &store.pool {
        Pool::Sqlite(_) => 1,
        Pool::Postgres(pg) => pg.current().options().get_max_connections(),
    };
    let mut held = Vec::new();
    for _ in 0..connections {
        held.push(store.begin_storage_transaction().await?);
    }
    if let Pool::Postgres(pg) = &store.pool
        && pg.metrics().0 >= 4
    {
        assert_eq!(
            connections + pg.snapshot_pool().options().get_max_connections(),
            pg.metrics().0
        );
        let access = tokio::time::timeout(
            Duration::from_secs(2),
            store.read_repository("owner", "project", Some(id)),
        )
        .await
        .expect("repository access starved by open transactions")?;
        assert!(matches!(access, crate::RepoRead::Allowed(r) if r.can_admin && r.can_write));
        tokio::time::timeout(
            Duration::from_secs(2),
            Box::pin(verify_policy_reads(&store, repo.id, id)),
        )
        .await
        .expect("push policy starved by open transactions")?;
    }
    let (owner, stranger, anonymous, valid, another, missing, _) = tokio::join!(biased;
        store.read_repository("owner", "project", Some(id)),
        store.read_repository("owner", "project", Some(other)),
        store.read_repository("owner", "project", None),
        store.identity_for_token(token.as_bytes()),
        store.identity_for_token(second.as_bytes()),
        store.identity_for_token(unknown.as_bytes()),
        async { drop(held); },
    );
    assert!(matches!(owner?, crate::RepoRead::Allowed(r) if r.can_admin && r.can_write));
    assert!(matches!(stranger?, crate::RepoRead::Forbidden));
    assert!(matches!(anonymous?, crate::RepoRead::Unauthenticated));
    assert_eq!(valid?.unwrap().id, id);
    assert_eq!(another?.unwrap().id, id);
    assert!(missing?.is_none());
    let tokens = store.list_personal_access_tokens(id).await?;
    assert_eq!(tokens.len(), 3);
    for token in tokens {
        let row = serde_json::to_value(token)?;
        assert_eq!(row["last_used_at"].is_string(), row["name"] != "unused");
    }
    let access = store
        .repository_mutation_access("owner", "project", id)
        .await?;
    assert!(!access.maintenance);
    assert!(matches!(access.read, crate::RepoRead::Allowed(current) if current.can_write));
    assert!(store.direct_merge_plan(repo.id, 1).await?.is_none());
    let job = |name: &str, level| PendingPushJob {
        name: name.to_owned(),
        image: "rust".into(),
        needs: String::new(),
        matrix_key: name.into(),
        labels: "linux".into(),
        runner_service_level: level,
    };
    let workflow = |level| {
        [PendingPushWorkflow {
            path: ".forge/workflow.yaml".into(),
            plan: WorkflowPlan::Jobs(vec![job("build", 1), job("test", level)]),
        }]
    };
    let allocate = async |workflows| {
        store
            .begin_pull_request_creation()
            .await?
            .allocate(
                &repo,
                actor,
                credential(),
                NewPullRequest {
                    title: "change",
                    description: "details",
                    source_branch: "refs/feature",
                    target_branch: "main",
                    is_draft: true,
                },
                Some(PullRequestWorkflows {
                    head: "abc",
                    workflows,
                }),
                &[],
            )
            .await
    };
    let reader = store
        .local_password("reader")
        .await?
        .unwrap()
        .verify(b"another-password")
        .unwrap();
    let PasswordLogin::Session(reader) = store
        .begin_password_login(
            reader,
            LoginContext {
                ip: "127.0.0.1",
                user_agent: "forge",
            },
        )
        .await?
    else {
        anyhow::bail!("reader login failed")
    };
    for permission in ["read", "write", "admin", "read"] {
        store
            .set_repository_collaborator(&repo, actor, "reader", Some(permission))
            .await
            .unwrap();
        let (discussion, writer) = store
            .begin_pull_request_change(
                &repo,
                &reader.identity,
                AccountCredential::BrowserSession(&reader.token),
            )
            .await
            .unwrap();
        assert_eq!(writer, permission != "read");
        discussion.commit().await?;
        let change = store
            .begin_reviewable_repository_change(&repo, &reader.identity)
            .await;
        if writer {
            let (tx, administrator) = change.unwrap();
            assert!(!administrator);
            tx.commit().await?;
        } else {
            assert!(matches!(
                change,
                Err(crate::PipelineControlError::Forbidden)
            ));
        }
    }
    store
        .set_repository_watch(
            &repo,
            &reader.identity,
            AccountCredential::BrowserSession(&reader.token),
            true,
        )
        .await
        .unwrap();
    store
        .set_repository_watch(&repo, actor, credential(), true)
        .await
        .unwrap();
    store
        .create_repository_webhook(
            &repo,
            &crate::CiRequestContext {
                actor,
                ip: "127.0.0.1",
                user_agent: "forge",
            },
            credential(),
            crate::NewRepositoryWebhook {
                url: "https://example.test/events",
                secret: "",
                events: "pr,push",
                transformer: "raw",
            },
        )
        .await
        .unwrap();
    let catalog = store.repository(repo.id).await?;
    let pushed_at = jiff::Timestamp::now();
    let effects =
        ["refs/heads/feature", "refs/heads/target"].map(|reference| crate::PushRefEffect {
            event_id: "branch-created",
            pusher: &actor.username,
            at: pushed_at,
            reference,
            before: "0000000000000000000000000000000000000000",
            after: "fea8af8168c85becb8bb4bec01ea6fcb7bb54a07",
        });
    let push = |actor_id| store.persist_push_ref_effects(&catalog, Some(actor_id), &effects, None);
    let push_effects = async || -> Result<(i64, i64)> {
        Ok(pr_query!(
            store,
            sqlx::query_as(
                "SELECT
            (SELECT COUNT(*) FROM activity_log WHERE repo_id=$1 AND kind='push'),
            (SELECT COUNT(*) FROM webhook_deliveries WHERE repo_id=$1 AND event='push')"
            )
            .bind(repo.id),
            fetch_one
        )?)
    };
    assert!(push(i64::MAX).await.is_err());
    assert_eq!(push_effects().await?, (0, 0));
    push(id).await?;
    push(id).await?;
    assert_eq!(push_effects().await?, (2, 2));
    let prepare = async |workflows| allocate(workflows).await?.prepare().await;
    let open = async |workflows| prepare(workflows).await?.commit().await;
    let invalid = workflow(4);
    assert!(matches!(
        open(&invalid).await,
        Err(PullRequestError::Unavailable(_))
    ));
    let mut valid = workflow(3);
    if let WorkflowPlan::Jobs(jobs) = &mut valid[0].plan {
        jobs[1].needs = "build".into();
    }
    drop(allocate(&valid).await.unwrap());
    drop(prepare(&valid).await.unwrap());
    let (a, b) = tokio::join!(open(&valid), open(&valid));
    let (a, b) = (a.unwrap(), b.unwrap());
    let mut numbers = [a.number, b.number];
    numbers.sort();
    assert_eq!(numbers, [1, 2]);
    let sources = [a.source_branch.as_str(), "unrelated"];
    let now = jiff::Timestamp::now();
    let targets = store
        .open_pr_targets_for_push(repo.id, &sources, now)
        .await?;
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[&a.source_branch], [a.target_branch.as_str()]);
    assert_eq!(
        store
            .open_pr_targets_for_push(repo.id, &sources[..1], now)
            .await?,
        targets
    );
    assert!(
        store
            .open_pr_targets_for_push(repo.id, &sources, pushed_at)
            .await?
            .is_empty()
    );
    assert!(
        store
            .open_pr_targets_for_push(repo.id, &[], now)
            .await?
            .is_empty()
    );
    let effects: (i64, i64, i64, i64) = pr_query!(
        store, sqlx::query_as("SELECT
            (SELECT COUNT(*) FROM activity_log WHERE repo_id=$1 AND kind='pr.opened'),
            (SELECT COUNT(*) FROM webhook_deliveries WHERE repo_id=$1 AND event='pr.opened'),
            (SELECT COUNT(*) FROM notifications WHERE repo_id=$1 AND kind='pr.opened' AND user_id=$2),
            (SELECT COUNT(*) FROM notifications WHERE repo_id=$1 AND kind='pr.opened' AND user_id=$3)")
            .bind(repo.id).bind(other).bind(id), fetch_one
    )?;
    assert_eq!(effects, (2, 2, 2, 0));
    let jobs: Vec<(String, String, i32)> = pr_query!(
        store,
        sqlx::query_as(
            "SELECT p.ref, j.name, j.runner_service_level FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id ORDER BY p.id, j.id"
        ),
        fetch_all
    )?;
    assert_eq!(jobs.len(), 4);
    for pair in jobs.chunks_exact(2) {
        assert_eq!(
            pair[0],
            ("refs/heads/refs/feature".into(), "build".into(), 1)
        );
        assert_eq!(
            pair[1],
            ("refs/heads/refs/feature".into(), "test".into(), 3)
        );
    }
    let runs = store.repository_pipelines(repo.id, id, 2).await?;
    assert_eq!(runs.len(), 2);
    for run in runs {
        let (detail, jobs) = store
            .repository_pipeline_detail(RepositoryKey::Known(&repo), id, run.id)
            .await?
            .unwrap();
        let (by_path, path_jobs) = store
            .repository_pipeline_detail(RepositoryKey::Path("owner", "PROJECT"), id, run.id)
            .await?
            .unwrap();
        assert_eq!(by_path.id, run.id);
        assert_eq!(path_jobs.len(), jobs.len());
        for key in [
            RepositoryKey::Path("other", "project"),
            RepositoryKey::Path("owner", "other"),
        ] {
            assert!(
                store
                    .repository_pipeline_detail(key, id, run.id)
                    .await?
                    .is_none()
            );
        }
        assert_eq!(detail.id, run.id);
        assert_eq!(detail.status, run.status);
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].name, "build");
        assert_eq!(jobs[1].dependency_ids, [jobs[0].id]);
        assert!(
            store
                .repository_pipeline_detail(RepositoryKey::Path("owner", "project"), 0, run.id)
                .await?
                .is_none()
        );
    }
    assert_eq!(a.author, actor.username);
    assert!(a.is_draft);
    let peer = match database {
        Database::Postgres(_) => Box::pin(Store::open(&database, Access::ReadWrite)).await?,
        Database::Sqlite(_) => store.clone(),
    };
    if let Pool::Postgres(pool) = &store.pool {
        let (mut tx, _) = peer
            .begin_discussion(&repo, actor, credential(), DiscussionLock::PullRequest)
            .await
            .unwrap();
        lock_pull_request(&mut tx, repo.id, a.number).await.unwrap();
        let editable: Option<i64> =
            sqlx::query_scalar("SELECT id FROM repos WHERE id = $1 FOR NO KEY UPDATE SKIP LOCKED")
                .bind(repo.id)
                .fetch_optional(pool)
                .await?;
        assert_eq!(editable, None);
        let push = || crate::PushWorkflowEvent {
            repo_id: repo.id,
            id: "journal-1",
            reference: "refs/heads/feature",
            commit: "abc",
            trigger: crate::PushWorkflowTrigger::Push,
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::try_join!(
                store.queue_push_workflows(push(), &valid),
                store.queue_push_workflows(push(), &valid)
            )
        })
        .await??;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pipelines WHERE repo_id=$1 AND trigger='push'",
        )
        .bind(repo.id)
        .fetch_one(pool)
        .await?;
        assert_eq!(count, 1);
        tokio::time::timeout(
            Duration::from_secs(2),
            store.add_pull_request_comment(
                &repo,
                b.number,
                actor,
                credential(),
                "independent",
                &[],
            ),
        )
        .await?
        .unwrap();
        tx.commit().await?;
    }
    let close = || {
        store.change_pull_request(
            &repo,
            &a,
            actor,
            credential(),
            PullRequestChange::Close,
            None,
        )
    };
    let (first, second) = tokio::join!(close(), close());
    let closed = match (first, second) {
        (Ok(pr), Err(PullRequestError::Changed)) | (Err(PullRequestError::Changed), Ok(pr)) => pr,
        result => anyhow::bail!("conflicting close results {result:?}"),
    };
    assert_eq!(closed.state, "closed");
    assert_eq!(closed.closed_at.as_ref(), Some(&closed.updated_at));
    let reopened = store
        .change_pull_request(
            &repo,
            &closed,
            actor,
            credential(),
            PullRequestChange::Reopen,
            Some(PullRequestWorkflows {
                head: "abc",
                workflows: &[],
            }),
        )
        .await
        .unwrap();
    assert_eq!(reopened.state, "open");
    assert!(reopened.closed_at.is_none());
    let ready = store
        .change_pull_request(
            &repo,
            &reopened,
            actor,
            credential(),
            PullRequestChange::SetDraft(false),
            None,
        )
        .await
        .unwrap();
    let persisted = store.pull_request(repo.id, ready.number).await?.unwrap();
    assert!(!ready.is_draft);
    assert_eq!(
        serde_json::to_value(&ready)?,
        serde_json::to_value(&persisted)?
    );
    assert_eq!(ready.updated_at, persisted.updated_at);
    let plan = store
        .direct_merge_plan(repo.id, ready.number)
        .await?
        .unwrap();
    assert_eq!(plan.request.id, ready.id);
    assert_eq!(plan.approval_root, store.push_approval_root(repo.id).await?);
    assert_eq!(
        plan.storage_limit,
        store.merge_git_storage_limit(repo.id).await?
    );
    assert!(plan.secret_mode == store.repo_secret_protection(repo.id).await?);
    assert!(!plan.queued && !plan.require_codeowner_review);
    let context = crate::CiRequestContext {
        actor,
        ip: "127.0.0.1",
        user_agent: "forge",
    };
    for (pattern, expected) in [("release/*", false), ("ma*", true)] {
        let rule = store
            .save_branch_protection(
                &repo,
                &context,
                crate::BranchProtectionUpdate {
                    pattern: pattern.into(),
                    require_pr: true,
                    block_force_push: true,
                    block_deletion: true,
                    require_codeowner_review: Some(true),
                    required_approvals: None,
                },
            )
            .await
            .unwrap();
        let plan = store
            .direct_merge_plan(repo.id, ready.number)
            .await?
            .unwrap();
        assert_eq!(plan.require_codeowner_review, expected);
        assert_eq!(
            plan.require_codeowner_review,
            store
                .merge_review_protection(repo.id, &ready.target_branch)
                .await?
                .require_codeowner_review
        );
        assert!(
            store
                .delete_branch_protection(&repo, &context, rule)
                .await
                .unwrap()
        );
    }
    let size = store.repository_size(repo.id).await?.unwrap();
    if let Pool::Postgres(pool) = &peer.pool {
        let mut reservation = pool.begin().await?;
        sqlx::query("SELECT id FROM repos WHERE id = $1 FOR SHARE")
            .bind(repo.id)
            .fetch_one(&mut *reservation)
            .await?;
        assert!(
            !tokio::time::timeout(
                Duration::from_secs(2),
                store.try_reconcile_repository_size(repo.id, size, size + 1, true)
            )
            .await??
        );
        reservation.commit().await?;
    }
    assert!(
        store
            .reconcile_repository_size(repo.id, size, size + 2)
            .await?
    );
    assert!(
        !store
            .reconcile_repository_size(repo.id, size, size + 1)
            .await?
    );
    assert_eq!(store.repository_size(repo.id).await?, Some(size + 2));
    let payload = serde_json::value::to_raw_value(&ready)?;
    let merged_at = jiff::Timestamp::now();
    let commit = "fea8af8168c85becb8bb4bec01ea6fcb7bb54a07";
    let reserve = |limit, staged_size| {
        Box::pin(store.reserve_direct_pull_request_merge(
            &repo,
            credential(),
            &context,
            crate::QueueMergeCandidate {
                request: &ready,
                head: commit,
                advertised_default: true,
                approval_root: plan.approval_root,
                codeowners: None,
                workflow: "",
            },
            crate::DirectMergePolicy {
                source: None,
                secret_mode: plan.secret_mode,
                storage: crate::MergeStorageAdmission { limit, staged_size },
            },
        ))
    };
    assert!(matches!(
        reserve(plan.storage_limit, Some(size)).await,
        Err(crate::MergeQueueError::QueueChanged)
    ));
    assert!(matches!(
        reserve(plan.storage_limit + 1, None).await,
        Err(crate::MergeQueueError::QueueChanged)
    ));
    assert!(plan.secret_mode == crate::SecretProtectionMode::Disabled);
    for mode in [crate::SecretProtectionMode::Block, plan.secret_mode] {
        store
            .save_repository_secret_protection(&repo, &context, mode)
            .await
            .unwrap();
        let push = store.push_policy_repository(repo.id, id).await?.unwrap();
        assert_eq!(push.approval_root(), plan.approval_root);
        assert!(push.secret_mode()? == mode);
        let current = store
            .direct_merge_plan(repo.id, ready.number)
            .await?
            .unwrap();
        assert!(current.secret_mode == mode);
        if mode != plan.secret_mode {
            assert!(matches!(
                reserve(plan.storage_limit, None).await,
                Err(crate::MergeQueueError::QueueChanged)
            ));
        }
    }
    for workflow in [".forge/workflow.yaml", ""] {
        store
            .configure_pull_request_queue(
                &repo,
                credential(),
                &context,
                &crate::MergeQueueSetting {
                    workflow: workflow.into(),
                    branch: ready.target_branch.clone(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let observed = store
            .direct_merge_plan(repo.id, ready.number)
            .await?
            .unwrap();
        assert_eq!(observed.queued, !workflow.is_empty());
        if observed.queued {
            assert!(matches!(
                reserve(plan.storage_limit, None).await,
                Err(crate::MergeQueueError::MergeBlocked(_))
            ));
        }
    }
    let reservation = reserve(plan.storage_limit, Some(size + 2)).await.unwrap();
    if let Pool::Postgres(pool) = &peer.pool {
        sqlx::query("UPDATE webhooks SET events = 'pr.merged,push' WHERE repo_id = $1")
            .bind(repo.id)
            .execute(pool)
            .await?;
    }
    let merged = reservation
        .finish_merge(repo.id, ready.id, "merge", commit, merged_at)
        .await?;
    let stored = store.pull_request(repo.id, ready.number).await?.unwrap();
    assert_eq!(merged.merge_event_id, "merge");
    assert_eq!(merged.merge_commit.as_deref(), Some(commit));
    assert_eq!(merged.author, ready.author);
    assert_eq!(
        serde_json::to_value(&merged)?,
        serde_json::to_value(&stored)?
    );
    for event in ["merge", "other"] {
        let retry =
            crate::DirectMergeReservation::from(store.begin_authorization_snapshot().await?)
                .finish_merge(repo.id, ready.id, event, commit, merged_at)
                .await;
        if event == "merge" {
            assert_eq!(
                serde_json::to_value(retry?)?,
                serde_json::to_value(&merged)?
            );
        } else {
            assert!(retry.is_err());
        }
    }
    let deliveries = async || -> Result<i64> {
        Ok(pr_query!(
            store,
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM webhook_deliveries WHERE repo_id=$1 AND event='pr.merged'"
            )
            .bind(repo.id),
            fetch_one
        )?)
    };
    assert_eq!(deliveries().await?, 0);
    let replay = async |event_id: &str, before: &str, after: &str, actor_id| {
        store
            .persist_push_ref_effects(
                &catalog,
                Some(actor_id),
                &[crate::PushRefEffect {
                    event_id,
                    pusher: &actor.username,
                    at: merged_at,
                    reference: "refs/heads/main",
                    before,
                    after,
                }],
                Some(crate::RecordedMergeEffect {
                    pr_id: ready.id,
                    auto: false,
                    queue_entry: 0,
                    payload: &payload,
                }),
            )
            .await
    };
    let previous = "1234567890123456789012345678901234567890";
    let counts = push_effects().await?;
    replay("other", commit, commit, id).await?;
    assert!(replay("merge", commit, previous, id).await.is_err());
    assert!(replay("merge", previous, commit, i64::MAX).await.is_err());
    assert_eq!(deliveries().await?, 0);
    assert_eq!(push_effects().await?, counts);
    for _ in 0..2 {
        replay("merge", previous, commit, id).await?;
        assert_eq!(deliveries().await?, 1);
        assert_eq!(push_effects().await?, (counts.0 + 1, counts.1 + 1));
        let notices: i64 = pr_query!(
            store,
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM notifications WHERE repo_id=$1 AND kind='pr.merged' AND user_id=$2"
            )
            .bind(repo.id)
            .bind(ready.author_id),
            fetch_one
        )?;
        assert_eq!(notices, 1);
    }
    store
        .set_repository_archived(&repo, actor, true)
        .await
        .unwrap();
    assert!(
        matches!(store.recheck_repository(&repo, Some(actor.id)).await?, crate::RepoRead::Allowed(current) if current.is_archived && !current.can_write)
    );
    assert!(matches!(
        open(&valid).await,
        Err(PullRequestError::Archived)
    ));
    store
        .set_repository_archived(&repo, actor, false)
        .await
        .unwrap();
    store
        .update_repository_settings(&repo, actor, "", true, "trunk", None)
        .await
        .unwrap();
    assert!(
        matches!(store.recheck_repository(&repo, Some(actor.id)).await?, crate::RepoRead::Allowed(current) if current.default_branch == "trunk")
    );
    assert!(matches!(open(&valid).await, Err(PullRequestError::Changed)));
    let mut tx = store.begin_storage_transaction().await?;
    storage_query!(
        &mut tx,
        sqlx::query("UPDATE repos SET default_branch='main' WHERE id=$1").bind(repo.id),
        execute
    )?;
    storage_query!(
        &mut tx,
        sqlx::query("UPDATE site_settings SET maintenance=1 WHERE id=1"),
        execute
    )?;
    tx.commit().await?;
    assert!(
        store
            .repository_mutation_access("owner", "project", id)
            .await?
            .maintenance
    );
    assert!(matches!(
        open(&valid).await,
        Err(PullRequestError::Maintenance(_))
    ));
    store.delete_browser_session(&session.token).await?;
    assert!(matches!(
        open(&valid).await,
        Err(PullRequestError::Unauthorized)
    ));
    Ok(())
}
