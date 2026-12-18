use crate::{
    Pool, PullRequest, Repository, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    pull_requests::{SELECT_PR, returning_pr},
    webhooks::{enqueue_subscriptions, subscriptions},
};
use anyhow::{Context, Result};
use jiff::Timestamp;
use serde::Serialize;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub struct PushRefEffect<'a> {
    pub event_id: &'a str,
    pub pusher: &'a str,
    pub at: Timestamp,
    pub reference: &'a str,
    pub before: &'a str,
    pub after: &'a str,
}

pub struct RecordedMergeEffect<'a> {
    pub pr_id: i64,
    pub auto: bool,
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
    ($store:expr, $query:expr, $fetch:ident) => {
        match &$store.pool {
            Pool::Sqlite(pool) => ($query).$fetch(pool).await,
            Pool::Postgres(pool) => ($query).$fetch(pool).await,
        }
    };
}

impl crate::DirectMergeReservation {
    pub async fn finish_merge(
        mut self,
        repo_id: i64,
        pr_id: i64,
        event_id: &str,
        commit: &str,
        at: Timestamp,
    ) -> Result<PullRequest> {
        let updated =
            match Store::finalize_merge(&mut self.0, repo_id, pr_id, event_id, commit, at).await? {
                Some(updated) => updated,
                None => {
                    let sql = format!(
                        "{SELECT_PR} WHERE p.id = $1 AND p.repo_id = $2 AND p.merge_event_id = $3"
                    );
                    storage_query!(
                        &mut self.0,
                        sqlx::query_as(sqlx::AssertSqlSafe(sql))
                            .bind(pr_id)
                            .bind(repo_id)
                            .bind(event_id),
                        fetch_one
                    )
                    .context("published merge does not match the recorded pull request")?
                }
            };
        self.finish().await?;
        Ok(updated)
    }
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

    pub async fn persist_push_ref_effects(
        &self,
        repo: &Repository,
        actor_id: Option<i64>,
        effects: &[PushRefEffect<'_>],
        merge: Option<RecordedMergeEffect<'_>>,
    ) -> Result<()> {
        if merge.is_none() && effects.iter().all(|e| e.before == e.after) {
            return Ok(());
        }
        self.require_write_access()?;
        let created = now();
        let mut tx = self.begin_storage_transaction().await?;
        let winner = match (merge, effects) {
            (Some(merge), [update]) => Self::recover_merge(&mut tx, repo.id, merge.pr_id, update)
                .await?
                .then_some((merge, update)),
            (Some(_), _) => anyhow::bail!("a recorded merge requires one reference update"),
            (None, _) => None,
        };
        let hooks = subscriptions(&mut tx, repo.id).await?;
        if let Some((merge, update)) = winner {
            let event = if merge.auto {
                "pr.auto_merged"
            } else {
                "pr.merged"
            };
            let event_key = push_event_key(update.event_id, event, event);
            let payload = MergePayload {
                armed_by: merge.auto.then_some(update.pusher),
                merge_commit: update.after,
                merge_queue_entry_id: merge.queue_entry,
                pr: merge.payload,
                repo: repo.into(),
            };
            enqueue_subscriptions(
                &mut tx,
                repo.id,
                event,
                &payload,
                &hooks,
                Some((&event_key, update.at)),
            )
            .await?;
        }
        for effect in effects {
            if effect.before == effect.after {
                continue;
            }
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
            let body = serde_json::to_string(&payload)?;
            let entry: Option<i64> = storage_query!(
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
                enqueue_subscriptions(
                    &mut tx,
                    repo.id,
                    "push",
                    &payload,
                    &hooks,
                    Some((&event_key, effect.at)),
                )
                .await?;
                crate::notifications::Event::Push
                    .notify(&mut tx, id, actor_id.unwrap_or_default(), &created)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    async fn finalize_merge(
        tx: &mut UploadTransaction,
        repo_id: i64,
        pr_id: i64,
        event_id: &str,
        commit: &str,
        at: Timestamp,
    ) -> Result<Option<PullRequest>> {
        let when = format!("{:.9}", at);
        use crate::notifications::Event;
        const UPDATE: &str = returning_pr!(
            "UPDATE pull_requests SET state = 'merged', merge_commit = $1, merge_event_id = $2,
                    closed_at = $3, updated_at = $3, auto_merge_enabled = 0, auto_merge_style = '',
                    auto_merge_by = NULL, auto_merge_title = '', auto_merge_body = '',
                    auto_merge_armed_at = NULL, auto_merge_armed_head_sha = ''
                 WHERE id = $4 AND repo_id = $5 AND state <> 'merged'",
            "COALESCE(github_author, (SELECT CAST(username AS TEXT) FROM users WHERE users.id = pull_requests.author_id))"
        );
        let statement = match tx {
            UploadTransaction::Sqlite(_) => sqlx::AssertSqlSafe(UPDATE.to_owned()),
            UploadTransaction::Postgres(_) => Event::merge_update(UPDATE),
        };
        let updated = storage_query!(
            &mut *tx,
            sqlx::query_as(statement)
                .bind(commit)
                .bind(event_id)
                .bind(&when)
                .bind(pr_id)
                .bind(repo_id),
            fetch_optional
        )
        .context("finalize recorded pull request merge")?;
        if updated.is_some() && matches!(tx, UploadTransaction::Sqlite(_)) {
            Event::Merge.notify(tx, pr_id, 0, &when).await?;
        }
        Ok(updated)
    }

    async fn recover_merge(
        tx: &mut UploadTransaction,
        repo_id: i64,
        pr_id: i64,
        update: &PushRefEffect<'_>,
    ) -> Result<bool> {
        let lock = tx.locking_sql("", " FOR NO KEY UPDATE");
        let sql = format!(
            "SELECT state, merge_event_id, merge_commit FROM pull_requests
            WHERE id = $1 AND repo_id = $2{lock}"
        );
        let current: Option<(String, String, Option<String>)> = storage_query!(
            &mut *tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(pr_id)
                .bind(repo_id),
            fetch_optional
        )?;
        let Some((state, event_id, commit)) = current else {
            return Ok(false);
        };
        if state == "merged" {
            if event_id != update.event_id {
                return Ok(false);
            }
            anyhow::ensure!(
                commit.as_deref() == Some(update.after),
                "recorded merge commit differs from its published revision"
            );
            return Ok(true);
        }
        Ok(
            Self::finalize_merge(tx, repo_id, pr_id, update.event_id, update.after, update.at)
                .await?
                .is_some(),
        )
    }

    /// Returns targets of open same-repository PRs that existed at push time.
    pub async fn open_pr_targets_for_push(
        &self,
        repo_id: i64,
        sources: &[&str],
        pushed_at: Timestamp,
    ) -> Result<BTreeMap<String, Vec<String>>> {
        let mut targets = BTreeMap::new();
        if sources.is_empty() {
            return Ok(targets);
        }
        let (requested, input) = self.requested_values("$2", sources)?;
        let sql = format!(
            "SELECT DISTINCT source_branch, target_branch FROM pull_requests
             WHERE repo_id = $1 AND source_branch IN (SELECT value FROM {requested} AS branches)
                AND state = 'open' AND source_repo_id IS NULL AND created_at <= $3
             ORDER BY source_branch, target_branch"
        );
        let rows: Vec<(String, String)> = push_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(input)
                .bind(format!("{pushed_at:.9}")),
            fetch_all
        )
        .context("load push pull request targets")?;
        for (source, target) in rows {
            targets.entry(source).or_default().push(target);
        }
        Ok(targets)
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
