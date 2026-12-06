mod exposition;
#[cfg(test)]
mod tests;

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use axum::{
    Router,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use forged_store::{DatabaseMetrics, Store};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};

use crate::{Config, backup::catalog::latest_archive};

use super::host::{Process, process};

const REFRESH_INTERVAL: Duration = Duration::from_secs(10);
const COLLECTION_TIMEOUT: Duration = Duration::from_secs(2);
const LATENCY_BOUNDS: [u64; 5] = [5, 25, 100, 500, 2000];
const STATUS_CLASSES: [&str; 4] = ["2xx", "3xx", "4xx", "5xx"];

#[derive(Clone, Copy)]
struct RequestMetrics {
    classes: [u64; STATUS_CLASSES.len()],
    duration_buckets: [u64; LATENCY_BOUNDS.len() + 1],
    duration_sum: u64,
    failed_logins: u64,
}

const EMPTY_REQUESTS: RequestMetrics = RequestMetrics {
    classes: [0; STATUS_CLASSES.len()],
    duration_buckets: [0; LATENCY_BOUNDS.len() + 1],
    duration_sum: 0,
    failed_logins: 0,
};
static REQUESTS: Mutex<RequestMetrics> = Mutex::new(EMPTY_REQUESTS);
static BACKUP_MIRROR_FAILURES: AtomicU64 = AtomicU64::new(0);

impl RequestMetrics {
    fn observe(&mut self, status: StatusCode, elapsed: Duration, login: bool) {
        let class = match status.as_u16() {
            500.. => 3,
            400..=499 => 2,
            300..=399 => 1,
            _ => 0,
        };
        let millis = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        let bucket = LATENCY_BOUNDS.partition_point(|bound| *bound < millis);
        self.classes[class] += 1;
        self.duration_buckets[bucket] += 1;
        self.duration_sum = self.duration_sum.saturating_add(millis);
        if login
            && matches!(
                status,
                StatusCode::UNAUTHORIZED | StatusCode::TOO_MANY_REQUESTS
            )
        {
            self.failed_logins += 1;
        }
    }
}

pub(super) fn record_request(status: StatusCode, elapsed: Duration, login: bool) {
    REQUESTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .observe(status, elapsed, login);
}

pub(crate) fn backup_mirror_failed() {
    BACKUP_MIRROR_FAILURES.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn router(store: Store, config: &Config, local_workers: i64) -> Router {
    let state = Arc::new(Metrics {
        store,
        local_workers,
        started: Instant::now(),
        backups: config.backups_dir(),
        backup_interval: u64::try_from(config.backup_schedule_hours)
            .unwrap_or_default()
            .saturating_mul(3600),
        cache: AsyncMutex::new(None),
        files: Arc::new(Semaphore::new(1)),
    });
    Router::new()
        .route("/metrics", get(scrape))
        .with_state(state)
}

struct Metrics {
    store: Store,
    local_workers: i64,
    started: Instant,
    backups: PathBuf,
    backup_interval: u64,
    cache: AsyncMutex<Option<CachedSnapshot>>,
    files: Arc<Semaphore>,
}

struct CachedSnapshot {
    refreshed: Instant,
    snapshot: Option<Arc<Snapshot>>,
}

struct Snapshot {
    database: DatabaseMetrics,
    process: Process,
    last_backup: u64,
}

impl Metrics {
    async fn snapshot(&self) -> Option<Arc<Snapshot>> {
        // Share the result across concurrent scrapes, including failed attempts.
        let mut cache = self.cache.lock().await;
        if let Some(cached) = cache
            .as_ref()
            .filter(|cached| cached.refreshed.elapsed() < REFRESH_INTERVAL)
        {
            return cached.snapshot.clone();
        }
        let result = tokio::time::timeout(COLLECTION_TIMEOUT, self.collect())
            .await
            .context("deployment metric collection timed out")
            .and_then(|result| result);
        let snapshot = match result {
            Ok(snapshot) => Some(Arc::new(snapshot)),
            Err(error) => {
                eprintln!("Prometheus metric collection failed: {error:#}");
                None
            }
        };
        *cache = Some(CachedSnapshot {
            refreshed: Instant::now(),
            snapshot: snapshot.clone(),
        });
        snapshot
    }

    async fn collect(&self) -> Result<Snapshot> {
        let backups = self.backups.clone();
        // Keep the permit in the blocking task. Timing out a scrape must not
        // start more filesystem reads while a slow volume is still busy.
        let permit = self
            .files
            .clone()
            .try_acquire_owned()
            .context("metrics filesystem read is still running")?;
        let (database, (process, last_backup)) =
            tokio::try_join!(self.store.database_metrics(), async move {
                tokio::task::spawn_blocking(move || -> Result<_> {
                    let _permit = permit;
                    let last_backup = latest_archive(&backups)?
                        .and_then(|archive| archive.modified.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |age| age.as_secs());
                    Ok((process(), last_backup))
                })
                .await
                .context("join Prometheus filesystem collection")?
            })?;
        Ok(Snapshot {
            database,
            process,
            last_backup,
        })
    }
}

async fn scrape(State(state): State<Arc<Metrics>>) -> Response {
    let Some(snapshot) = state.snapshot().await else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::CACHE_CONTROL, "no-store")],
            "metrics unavailable\n",
        )
            .into_response();
    };
    let requests = *REQUESTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let out = exposition::render(
        &snapshot,
        requests,
        state.local_workers,
        state.started.elapsed().as_secs(),
        state.backup_interval,
    );
    (
        [
            (
                header::CONTENT_TYPE,
                "text/plain; version=0.0.4; charset=utf-8",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        out,
    )
        .into_response()
}
