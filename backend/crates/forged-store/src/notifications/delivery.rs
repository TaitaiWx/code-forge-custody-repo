use anyhow::{Context, Result};
use jiff::{SignedDuration, Timestamp};

use super::{Pool, Store};
use crate::{
    discussion_notifications::CAN_READ_DISCUSSION,
    lfs_write::{UploadTransaction, storage_query},
};

const MAX_ATTEMPTS: i64 = 5;

#[derive(sqlx::FromRow)]
pub struct NotificationMail {
    pub id: i64,
    attempts: i64,
    digest_ms: Option<i64>,
    user_id: i64,
}

pub enum MailOutcome {
    Sent,
    Skipped,
    Retry,
}

impl Store {
    pub async fn claim_notification_mail(&self, at: Timestamp) -> Result<Vec<NotificationMail>> {
        self.require_write_access()?;
        let date = jiff::tz::Offset::UTC.to_datetime(at).date();
        let midnight = jiff::tz::Offset::UTC.to_timestamp(date.at(0, 0, 0, 0))?;
        let next_day = midnight + SignedDuration::from_hours(24);
        let next_week = midnight
            + SignedDuration::from_hours(
                24 * (7 - i64::from(date.weekday().to_monday_zero_offset())),
            );
        let mut tx = self.begin_storage_transaction().await?;
        storage_query!(
            &mut tx,
            sqlx::query(
            "WITH fresh AS MATERIALIZED (
                SELECT n.id, CASE p.digest_cadence WHEN 'weekly' THEN CAST($1 AS BIGINT) ELSE CAST($2 AS BIGINT) END AS boundary
                FROM notifications n JOIN notif_prefs p ON p.user_id=n.user_id
                WHERE n.id IN (SELECT id FROM notifications WHERE mail_due_ms=0 ORDER BY id LIMIT 256)
                AND p.digest_cadence IN ('daily','weekly')
             )
             UPDATE notifications SET mail_digest_ms=(SELECT boundary FROM fresh WHERE fresh.id=notifications.id),
                 mail_status='digest', mail_due_ms=(SELECT boundary FROM fresh WHERE fresh.id=notifications.id)
             WHERE mail_due_ms=0 AND id IN (SELECT id FROM fresh)"
        )
            .bind(next_week.as_millisecond())
            .bind(next_day.as_millisecond()),
            execute
        )?;
        let lock = match self.pool {
            Pool::Sqlite(_) => "",
            Pool::Postgres(_) => " FOR UPDATE SKIP LOCKED",
        };
        let sql = format!(
            "UPDATE notifications SET mail_due_ms=$2, mail_status='sending', mail_attempts=mail_attempts+1
             WHERE id IN (SELECT n.id FROM notifications n WHERE n.mail_due_ms <= $1
                          AND (n.mail_due_ms<>0 OR NOT EXISTS (SELECT 1 FROM notif_prefs p
                               WHERE p.user_id=n.user_id AND p.digest_cadence IN ('daily','weekly')))
                          AND (n.mail_digest_ms IS NULL OR n.id=(SELECT MIN(s.id) FROM notifications s
                               WHERE s.user_id=n.user_id AND s.mail_digest_ms=n.mail_digest_ms))
                          ORDER BY n.mail_due_ms, n.id LIMIT 4{lock})
             RETURNING id,user_id,mail_attempts AS attempts,mail_digest_ms AS digest_ms"
        );
        let batch = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(at.as_millisecond())
                .bind((at + SignedDuration::from_secs(60)).as_millisecond()),
            fetch_all
        )
        .context("claim notification emails")?;
        tx.commit().await?;
        Ok(batch)
    }

    pub async fn notification_mail_payload(
        &self,
        delivery: &NotificationMail,
    ) -> Result<Vec<(String, String, String)>> {
        anyhow::ensure!(
            delivery.attempts <= MAX_ATTEMPTS,
            "notification delivery attempt limit reached"
        );
        let sql = format!(
            "SELECT CAST(recipient.email AS TEXT), n.summary, n.url
             FROM notifications n JOIN repos r ON r.id=n.repo_id AND r.deleted_at=''
             JOIN users recipient ON recipient.id=n.user_id
             LEFT JOIN notif_prefs prefs ON prefs.user_id=n.user_id
             JOIN notifications lease ON lease.id=$1 AND (n.id=lease.id OR n.mail_digest_ms=lease.mail_digest_ms)
             WHERE lease.mail_attempts=$2 AND lease.mail_status='sending' AND lease.mail_due_ms>$3
               AND lease.user_id=n.user_id
               AND n.user_id=$4 AND recipient.email<>'' AND COALESCE(recipient.email_verified_at,'')<>''
               AND n.created_at >= $5
               AND EXISTS(SELECT 1 FROM users u WHERE u.id=n.user_id AND {CAN_READ_DISCUSSION})
               AND (n.mail_actor_id IS NULL OR EXISTS(
                   SELECT 1 FROM users u WHERE u.id=n.mail_actor_id AND {CAN_READ_DISCUSSION}))
               AND CASE n.kind
                 WHEN 'mention' THEN 1
                 WHEN 'push' THEN COALESCE(prefs.push,0)
                 WHEN 'pr.comment' THEN COALESCE(prefs.pr_comment,1)
                 WHEN 'issue.comment' THEN COALESCE(prefs.issue_comment,1)
                 WHEN 'review_requested' THEN COALESCE(prefs.pr_review_request,1)
                 WHEN 'pr.opened' THEN COALESCE(prefs.pr_assigned,1)
                 WHEN 'pr.reviewed' THEN COALESCE(prefs.pr_comment,1)
                 WHEN 'pr.merged' THEN COALESCE(prefs.pr_merged,1)
                 WHEN 'issue.assigned' THEN COALESCE(prefs.issue_assigned,1)
                 WHEN 'issue.closed' THEN COALESCE(prefs.issue_closed,0)
                 WHEN 'issue.reopened' THEN COALESCE(prefs.issue_closed,0)
                 WHEN 'ci.failure' THEN COALESCE(prefs.ci_failed,1)
                 WHEN 'ci.success' THEN COALESCE(prefs.ci_succeeded,0)
                 WHEN 'deployment.failed' THEN COALESCE(prefs.ci_failed,1)
                 WHEN 'deployment.success' THEN COALESCE(prefs.ci_succeeded,0)
                 ELSE 0 END <> 0 ORDER BY n.id DESC LIMIT 51"
        );
        let now = Timestamp::now();
        notification_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(delivery.id)
                .bind(delivery.attempts)
                .bind(now.as_millisecond())
                .bind(delivery.user_id)
                .bind(
                    (now - SignedDuration::from_hours(if delivery.digest_ms.is_some() {
                        8 * 24
                    } else {
                        24
                    }))
                    .strftime("%Y-%m-%dT%H:%M:%S%.9fZ")
                    .to_string()
                ),
            fetch_all
        )
        .context("check notification email permissions")
    }

    pub async fn finish_notification_mail(
        &self,
        delivery: &NotificationMail,
        outcome: MailOutcome,
    ) -> Result<()> {
        self.require_write_access()?;
        let (status, retry) = match outcome {
            MailOutcome::Sent => ("sent", None),
            MailOutcome::Skipped => ("skipped", None),
            MailOutcome::Retry if delivery.attempts >= MAX_ATTEMPTS => ("failed", None),
            MailOutcome::Retry => (
                "retry",
                Some(Timestamp::now().as_millisecond() + (30_000_i64 << (delivery.attempts - 1))),
            ),
        };
        let mut tx = self.begin_storage_transaction().await?;
        storage_query!(
            &mut tx,
            sqlx::query(
                "WITH lease AS MATERIALIZED (
                   SELECT user_id,mail_digest_ms FROM notifications WHERE id=$3 AND mail_attempts=$4 AND mail_status='sending'
                 )
                 UPDATE notifications SET mail_status=$1,mail_due_ms=$2
                 WHERE id IN (
                     SELECT $3 FROM lease
                     UNION ALL SELECT n.id FROM notifications n JOIN lease l
                       ON n.user_id=l.user_id AND n.mail_digest_ms=l.mail_digest_ms
                       WHERE $1<>'retry' AND n.mail_status='digest'
                 ) AND (id<>$3 OR (mail_attempts=$4 AND mail_status='sending'))"
            )
            .bind(status)
            .bind(retry)
            .bind(delivery.id)
            .bind(delivery.attempts),
            execute
        )
        .context("record notification email outcome")?;
        tx.commit().await?;
        Ok(())
    }
}
