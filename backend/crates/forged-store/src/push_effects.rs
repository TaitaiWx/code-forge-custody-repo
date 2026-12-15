use crate::{Pool, Repository, Store, catalog::now, lfs_write::UploadTransaction};
use anyhow::{Context, Result, ensure};
use jiff::Timestamp;
use serde::Serialize;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};

pub struct PushRefEffect<'a> {
    pub event_id: &'a str,
    pub pusher: &'a str,
    pub at: Timestamp,
    pub reference: &'a str,
    pub before: &'a str,
    pub after: &'a str,
}

pub struct RecordedMergeEffect<'a> {
    pub event_id: &'a str,
    pub pr_id: i64,
    pub commit: &'a str,
    pub at: Timestamp,
    pub auto: bool,
    pub pusher: &'a str,
    pub queue_entry: i64,
    pub payload: &'a RawValue,
}

// Keep fields in alphabetical order so webhook payloads serialize to
// deterministic body bytes for signature verification.
#[derive(Serialize)]
struct PushPayload<'a> {
    #[serde(skip_serializing_if = "is_false")]
    deleted: bool,
    new_sha: &'a str,
    old_sha: &'a str,
    pusher: &'a str,
    #[serde(rename = "ref")]
    reference: &'a str,
    repo: WebhookRepository<'a>,
}

#[derive(Serialize)]
struct MergePayload<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    armed_by: Option<&'a str>,
    merge_commit: &'a str,
    #[serde(skip_serializing_if = "is_zero")]
    merge_queue_entry_id: i64,
    pr: &'a RawValue,
    repo: WebhookRepository<'a>,
}

#[derive(Serialize)]
struct WebhookRepository<'a> {
    id: i64,
    name: &'a str,
    owner: &'a str,
}

impl<'a> From<&'a Repository> for WebhookRepository<'a> {
    fn from(repo: &'a Repository) -> Self {
        Self {
            id: repo.id,
            name: &repo.name,
            owner: &repo.namespace,
        }
    }
}

#[derive(Serialize)]
struct WebhookBody<'a, T> {
    data: &'a T,
    event: &'a str,
    timestamp: String,
}

macro_rules! push_query {
    ($store:expr, $query:expr, execute) => {
        match &$store.pool {
            Pool::Sqlite(pool) => ($query).execute(pool).await.map(|_| ()),
            Pool::Postgres(pool) => ($query).execute(pool).await.map(|_| ()),
        }
    };
    ($store:expr, $query:expr, $fetch:ident) => {
        match &$store.pool {
            Pool::Sqlite(pool) => ($query).$fetch(pool).await,
            Pool::Postgres(pool) => ($query).$fetch(pool).await,
        }
    };
}

impl Store {
    /// Recover the published range when a direct merge has no retained review refs.
    pub async fn published_merge_range(
        &self,
        pull: &crate::PullRequest,
    ) -> Result<Option<[String; 2]>> {
        #[derive(serde::Deserialize)]
        struct Range {
            old_sha: String,
            new_sha: String,
        }
        if pull.merge_event_id.is_empty() {
            return Ok(None);
        }
        let key = push_event_key(
            &pull.merge_event_id,
            &format!("refs/heads/{}", pull.target_branch),
            "push",
        );
        let payload: Option<String> = push_query!(
            self,
            sqlx::query_scalar("SELECT payload FROM activity_log WHERE repo_id = $1 AND push_event_key = $2 AND kind = 'push'")
                .bind(pull.repo_id).bind(key),
            fetch_optional
        )?;
        let Some(payload) = payload else {
            return Ok(None);
        };
        let range: Range = serde_json::from_str(&payload)?;
        Ok((!range.old_sha.is_empty()
            && Some(range.new_sha.as_str()) == pull.merge_commit.as_deref())
        .then_some([range.old_sha, range.new_sha]))
    }

    /// Resolves a journal pusher for historical activity attribution.
    pub async fn push_effect_actor(&self, pusher: &str) -> Result<Option<i64>> {
        if pusher.is_empty() {
            return Ok(None);
        }
        // Historical journal records identify the pusher by username. Both
        // database schemas retain that username after account retirement.
        let sql = match &self.pool {
            Pool::Sqlite(_) => "SELECT id FROM users WHERE username = $1 AND id <> 0",
            Pool::Postgres(_) => {
                "SELECT id FROM users WHERE username = CAST($1 AS citext) AND id <> 0"
            }
        };
        push_query!(self, sqlx::query_scalar(sql).bind(pusher), fetch_optional)
            .context("look up push activity actor")
    }

    /// Persists webhook deliveries and activity for one changed ref.
    pub async fn persist_push_ref_effects(
        &self,
        repo: &Repository,
        actor_id: Option<i64>,
        effect: PushRefEffect<'_>,
    ) -> Result<()> {
        if effect.before == effect.after {
            return Ok(());
        }
        self.require_write_access()?;
        let payload = PushPayload {
            deleted: zero_object_id(effect.after),
            new_sha: effect.after,
            old_sha: if zero_object_id(effect.before) {
                ""
            } else {
                effect.before
            },
            pusher: effect.pusher,
            reference: effect.reference,
            repo: repo.into(),
        };
        let event_key = push_event_key(effect.event_id, effect.reference, "push");
        self.enqueue_repository_webhooks(repo.id, "push", Some(&event_key), &payload, effect.at)
            .await?;

        let body = serde_json::to_string(&payload)?;
        let created = now();
        let mut tx = self.begin_storage_transaction().await?;
        let entry: Option<i64> = crate::lfs_write::storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO activity_log (repo_id, actor_id, kind, payload, created_at, push_event_key)
                 VALUES ($1, $2, 'push', $3, $4, $5) ON CONFLICT(push_event_key) DO NOTHING RETURNING id"
            )
            .bind(repo.id)
            .bind(actor_id.filter(|&id| id != 0))
            .bind(&body)
            .bind(&created)
            .bind(&event_key),
            fetch_optional
        )
        .context("record push activity")?;
        if let Some(id) = entry {
            crate::notifications::Event::Push
                .notify(&mut tx, id, actor_id.unwrap_or_default(), &created)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Finalizes the PR for the winning Git publication and queues its webhook.
    pub async fn persist_recorded_merge_effects(
        &self,
        repo: &Repository,
        effect: RecordedMergeEffect<'_>,
    ) -> Result<()> {
        self.require_write_access()?;
        let when = format!("{:.9}", effect.at);
        let mut tx = self.begin_storage_transaction().await?;
        let updated: Option<i64> = crate::lfs_write::storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "UPDATE pull_requests SET state = 'merged', merge_commit = $1, merge_event_id = $2,
                    closed_at = $3, updated_at = $3, auto_merge_enabled = 0, auto_merge_style = '',
                    auto_merge_by = NULL, auto_merge_title = '', auto_merge_body = '',
                    auto_merge_armed_at = NULL, auto_merge_armed_head_sha = ''
                 WHERE id = $4 AND repo_id = $5 AND state <> 'merged'
                 RETURNING id"
            )
            .bind(effect.commit)
            .bind(effect.event_id)
            .bind(&when)
            .bind(effect.pr_id)
            .bind(repo.id),
            fetch_optional
        )
        .context("finalize recorded pull request merge")?;
        if updated.is_some() {
            crate::notifications::Event::Merge
                .notify(&mut tx, effect.pr_id, 0, &when)
                .await?;
        }
        tx.commit().await?;
        if updated.is_none() {
            // The publication winner can still enqueue the webhook after a
            // request handler committed the PR, or after interruption.
            let existing: Option<String> = push_query!(
                self,
                sqlx::query_scalar(
                    "SELECT merge_event_id FROM pull_requests WHERE id = $1 AND repo_id = $2"
                )
                .bind(effect.pr_id)
                .bind(repo.id),
                fetch_optional
            )
            .context("load recorded pull request merge receipt")?;
            if existing.as_deref() != Some(effect.event_id) {
                return Ok(());
            }
        }

        let event = if effect.auto {
            "pr.auto_merged"
        } else {
            "pr.merged"
        };
        let event_key = push_event_key(effect.event_id, event, event);
        let payload = MergePayload {
            armed_by: effect.auto.then_some(effect.pusher),
            merge_commit: effect.commit,
            merge_queue_entry_id: effect.queue_entry,
            pr: effect.payload,
            repo: repo.into(),
        };
        self.enqueue_repository_webhooks(repo.id, event, Some(&event_key), &payload, effect.at)
            .await
    }

    pub(crate) async fn enqueue_repository_webhooks(
        &self,
        repo_id: i64,
        event: &str,
        event_key: Option<&str>,
        payload: &impl Serialize,
        at: Timestamp,
    ) -> Result<()> {
        let hooks: Vec<(i64, String)> = push_query!(
            self,
            sqlx::query_as(
                "SELECT id, events FROM webhooks WHERE repo_id = $1 AND active <> 0 ORDER BY id"
            )
            .bind(repo_id),
            fetch_all
        )
        .context("load repository webhooks")?;
        if hooks.is_empty() {
            return Ok(());
        }
        let body = webhook_body(event, payload, at)?;

        // Individual inserts let the journal retry incomplete dispatches.
        // Continue through every subscription after an individual failure.
        let mut failures = Vec::new();
        for (hook_id, subscriptions) in hooks {
            if !subscribes(&subscriptions, event) {
                continue;
            }
            let created = now();
            let result = push_query!(
                self,
                sqlx::query(
                    "INSERT INTO webhook_deliveries (webhook_id, repo_id, event, payload, status,
                         attempts, attempt_max, next_run_at, created_at, push_event_key)
                     VALUES ($1, $2, $3, $4, 'pending', 0, 5, $5, $5, $6)
                     ON CONFLICT(webhook_id, push_event_key) DO NOTHING"
                )
                .bind(hook_id)
                .bind(repo_id)
                .bind(event)
                .bind(&body)
                .bind(&created)
                .bind(event_key),
                execute
            );
            if let Err(err) = result {
                failures.push(format!("enqueue repository webhook {hook_id}: {err}"));
            }
        }
        ensure!(failures.is_empty(), "{}", failures.join("\n"));
        Ok(())
    }

    /// Returns targets of open same-repository PRs that existed at push time.
    pub async fn open_pr_targets_for_push(
        &self,
        repo_id: i64,
        source: &str,
        pushed_at: Timestamp,
    ) -> Result<Vec<String>> {
        // Both runtimes store PR creation times as fixed-width UTC timestamps.
        let pushed_at = format!("{pushed_at:.9}");
        push_query!(
            self,
            sqlx::query_scalar(
                "SELECT DISTINCT target_branch FROM pull_requests
                 WHERE repo_id = $1 AND source_branch = $2
                    AND state = 'open' AND source_repo_id IS NULL AND created_at <= $3
                 ORDER BY target_branch"
            )
            .bind(repo_id)
            .bind(source)
            .bind(pushed_at),
            fetch_all
        )
        .context("load push pull request targets")
    }
}

fn zero_object_id(id: &str) -> bool {
    id.bytes().all(|byte| byte == b'0')
}

fn is_false(value: &bool) -> bool {
    !value
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

pub(crate) fn subscribes(subscriptions: &str, event: &str) -> bool {
    subscriptions.split(',').map(str::trim).any(|subscription| {
        !subscription.is_empty()
            && (subscription == "*"
                || subscription == event
                || event
                    .strip_prefix(subscription)
                    .is_some_and(|suffix| suffix.starts_with('.')))
    })
}

pub(crate) fn webhook_body(event: &str, payload: &impl Serialize, at: Timestamp) -> Result<String> {
    let timestamp = at.strftime("%Y-%m-%dT%H:%M:%S%.9f").to_string();
    Ok(serde_json::to_string(&WebhookBody {
        data: payload,
        event,
        timestamp: format!("{}Z", timestamp.trim_end_matches('0').trim_end_matches('.')),
    })?)
}

pub(crate) fn push_event_key(event_id: &str, scope: &str, event: &str) -> String {
    // Compute the stable SHA-256 deduplication key for a push event.
    hex::encode(Sha256::digest(format!("{event_id}\0{scope}\0{event}")))
}
