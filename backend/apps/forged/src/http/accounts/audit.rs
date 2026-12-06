use std::{borrow::Cow, collections::BTreeMap};

use anyhow::Context;
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{DateTime, SecondsFormat, Utc};
use forged_store::{AdminAuditEvent, AuditFilters, Store};
use futures_util::{StreamExt, TryStreamExt, stream};
use serde_json::{Map, Value};
use tokio::sync::mpsc;

use super::{AccountState, retry, site_admin, unavailable};
use crate::http::{api_error, private_response};

const AUDIT_HEADER: &str =
    "id,ts,actor_id,actor_name,action,target_type,target_id,target_name,ip,user_agent,detail\n";
const ACTIVITY_HEADER: &str = "id,created_at,actor,kind,repo_id,payload_json\n";
const ZERO_TIME: &str = "0001-01-01T00:00:00Z";
const CSV_CHUNK: usize = 64 * 1024;
const QUERY_KEYS: &[&str] = &[
    "action",
    "actor_id",
    "target_type",
    "target_id",
    "since",
    "until",
    "cursor",
    "limit",
    "format",
];

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/admin/audit", get(list_audit))
        .route("/api/admin/audit.csv", get(export_activity))
}

async fn list_audit(
    State(state): State<AccountState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, Response> {
    site_admin(&state, &headers).await?;
    let query = AuditQuery::new(raw.as_deref().unwrap_or_default())?;
    let mut rows = state
        .store
        .list_admin_audit(query.filters()?)
        .await
        .map_err(unavailable)?;
    for row in &mut rows {
        row.event.ts = audit_timestamp(&row.event.ts);
    }
    if query.csv {
        return Ok(csv_response(
            "attachment; filename=\"forged-audit-events.csv\"",
            Body::from(events_csv(&rows)),
        ));
    }
    Ok(private_response(Json(rows).into_response()))
}

async fn export_activity(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    site_admin(&state, &headers).await?;
    let permit = state
        .activity_exports
        .clone()
        .try_acquire_owned()
        .map_err(|_| retry(StatusCode::SERVICE_UNAVAILABLE, "activity export is busy"))?;
    let (sender, mut receiver) = mpsc::channel(2);
    tokio::spawn(async move {
        let _permit = permit;
        tokio::select! {
            _ = sender.closed() => {},
            result = write_activity_csv(&state.store, &sender) => {
                if let Err(error) = result {
                    let _ = sender.send(Err(error)).await;
                }
            }
        }
    });
    // Return a normal error response if the database fails before the first chunk.
    let first = receiver
        .recv()
        .await
        .ok_or_else(|| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "activity export unavailable",
            )
        })?
        .map_err(unavailable)?;
    let remaining = stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|chunk| (chunk, receiver))
    });
    let body = Body::from_stream(stream::iter([Ok(first)]).chain(remaining));
    Ok(csv_response(
        "attachment; filename=\"forged-audit.csv\"",
        body,
    ))
}

async fn write_activity_csv(
    store: &Store,
    sender: &mpsc::Sender<anyhow::Result<Bytes>>,
) -> anyhow::Result<()> {
    let mut rows = store.export_activity();
    let mut chunk = String::from(ACTIVITY_HEADER);
    while let Some(row) = rows.try_next().await.context("read activity export")? {
        let timestamp = DateTime::parse_from_rfc3339(&row.created_at)
            .map(|value| {
                value
                    .with_timezone(&Utc)
                    .to_rfc3339_opts(SecondsFormat::Secs, true)
            })
            .unwrap_or_else(|_| ZERO_TIME.to_owned());
        let repo_id = row.repo_id.map(|id| id.to_string()).unwrap_or_default();
        let payload: Option<Map<String, Value>> =
            serde_json::from_str(&row.payload).unwrap_or_default();
        let payload = serde_json::to_string(&payload)?;
        csv_record(
            &mut chunk,
            [
                &row.id.to_string(),
                &timestamp,
                &csv_text(&row.actor_name),
                &csv_text(&row.kind),
                &repo_id,
                &payload,
            ],
        );
        if chunk.len() >= CSV_CHUNK
            && sender
                .send(Ok(Bytes::from(std::mem::take(&mut chunk))))
                .await
                .is_err()
        {
            return Ok(());
        }
    }
    if !chunk.is_empty() {
        let _ = sender.send(Ok(Bytes::from(chunk))).await;
    }
    Ok(())
}

fn events_csv(rows: &[AdminAuditEvent]) -> String {
    let mut csv = String::from(AUDIT_HEADER);
    for row in rows {
        let event = &row.event;
        csv_record(
            &mut csv,
            [
                &event.id.to_string(),
                &event.ts,
                &row.actor_id.to_string(),
                &csv_text(&event.actor_name),
                &csv_text(&event.action),
                &csv_text(&event.target_type),
                &event.target_id.to_string(),
                &csv_text(&row.target_name),
                &csv_text(&event.ip),
                &csv_text(&row.user_agent),
                &csv_text(&event.detail),
            ],
        );
    }
    csv
}

fn csv_record<const N: usize>(csv: &mut String, fields: [&str; N]) {
    for (index, value) in fields.into_iter().enumerate() {
        if index != 0 {
            csv.push(',');
        }
        if value.contains([',', '"', '\r', '\n']) || value.trim_start() != value {
            csv.push('"');
            for (index, part) in value.split('"').enumerate() {
                if index != 0 {
                    csv.push_str("\"\"");
                }
                csv.push_str(part);
            }
            csv.push('"');
        } else {
            csv.push_str(value);
        }
    }
    csv.push('\n');
}

fn csv_text(value: &str) -> Cow<'_, str> {
    if value.trim_start().starts_with(['=', '+', '-', '@']) {
        Cow::Owned(format!("'{value}"))
    } else {
        Cow::Borrowed(value)
    }
}

fn csv_response(disposition: &'static str, body: Body) -> Response {
    let mut response = Response::new(body);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static(disposition),
    );
    private_response(response)
}

fn audit_timestamp(value: &str) -> String {
    DateTime::parse_from_rfc3339(value)
        .map(|value| {
            let value = value
                .with_timezone(&Utc)
                .format("%Y-%m-%dT%H:%M:%S%.9f")
                .to_string();
            format!("{}Z", value.trim_end_matches('0').trim_end_matches('.'))
        })
        .unwrap_or_else(|_| ZERO_TIME.to_owned())
}

struct AuditQuery<'a> {
    values: BTreeMap<Cow<'a, str>, Cow<'a, str>>,
    csv: bool,
}

impl<'a> AuditQuery<'a> {
    fn new(raw: &'a str) -> Result<Self, Response> {
        let mut values = BTreeMap::new();
        let mut duplicate = None;
        for (name, value) in url::form_urlencoded::parse(raw.as_bytes()) {
            if !QUERY_KEYS.contains(&name.as_ref()) {
                continue;
            }
            match values.entry(name) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(value);
                }
                std::collections::btree_map::Entry::Occupied(entry) => {
                    duplicate = Some(entry.key().to_string());
                }
            }
        }
        let csv = values.get("format").is_some_and(|value| value == "csv");
        if csv && let Some(duplicate) = duplicate {
            return Err(bad_filter(format!("duplicate audit filter {duplicate}")));
        }
        Ok(Self { values, csv })
    }

    fn filters(&self) -> Result<AuditFilters<'_>, Response> {
        let since = self.time("since")?;
        let until = self.time("until")?;
        if self.csv && matches!((since, until), (Some(a), Some(b)) if b < a) {
            return Err(bad_filter(
                "audit filter until must be on or after since".to_owned(),
            ));
        }
        Ok(AuditFilters {
            action: self.value("action"),
            actor_id: self.positive("actor_id", i64::MAX)?,
            target_type: self.value("target_type"),
            target_id: self.positive("target_id", i64::MAX)?,
            cursor: self.positive("cursor", i64::MAX)?,
            limit: self.positive("limit", 500)?.unwrap_or(100),
            since,
            until,
        })
    }

    fn value(&self, name: &str) -> Option<&str> {
        self.values
            .get(name)
            .map(Cow::as_ref)
            .filter(|value| !value.is_empty())
    }

    fn positive(&self, name: &str, max: i64) -> Result<Option<i64>, Response> {
        self.parse(name, |value| {
            value
                .parse::<i64>()
                .ok()
                .filter(|value| (1..=max).contains(value))
        })
    }

    fn time(&self, name: &str) -> Result<Option<DateTime<Utc>>, Response> {
        self.parse(name, |value| {
            DateTime::parse_from_rfc3339(value)
                .ok()
                .map(|value| value.with_timezone(&Utc))
        })
    }

    fn parse<T>(
        &self,
        name: &str,
        parse: impl FnOnce(&str) -> Option<T>,
    ) -> Result<Option<T>, Response> {
        let Some(value) = self.value(name) else {
            return Ok(None);
        };
        let parsed = parse(value);
        if self.csv && parsed.is_none() {
            return Err(bad_filter(format!("invalid audit filter {name}")));
        }
        Ok(parsed)
    }
}

fn bad_filter(message: String) -> Response {
    private_response(
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": message })),
        )
            .into_response(),
    )
}
