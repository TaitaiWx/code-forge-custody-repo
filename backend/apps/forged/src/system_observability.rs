mod host;
pub(crate) mod logs;
pub(crate) mod metrics;
pub(crate) mod telemetry;

use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use forged_store::{SystemRepositorySizes, SystemStorageUsage};
use serde::Serialize;
use tokio::sync::Mutex;

pub(crate) use host::{collect_host, disk_usage_percent, sqlite_size};

pub(crate) const STORAGE_CACHE_TTL: Duration = Duration::from_secs(30);

pub(crate) struct SystemObservability {
    started: Instant,
    started_at: DateTime<Utc>,
    pub(crate) usage: Mutex<Option<(Instant, SystemStorageUsage)>>,
    pub(crate) repositories: Mutex<Option<(Instant, SystemRepositorySizes)>>,
}

impl SystemObservability {
    pub(crate) fn new() -> Self {
        Self {
            started: Instant::now(),
            started_at: Utc::now(),
            usage: Mutex::new(None),
            repositories: Mutex::new(None),
        }
    }

    pub(crate) fn stats(&self, host: host::HostStats, storage: SystemStorageUsage) -> SystemStats {
        SystemStats {
            runtime: "rust",
            version: crate::VERSION,
            started_at: self.started_at,
            uptime_sec: self.started.elapsed().as_secs(),
            host,
            storage,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct SystemStats {
    runtime: &'static str,
    version: &'static str,
    started_at: DateTime<Utc>,
    uptime_sec: u64,
    #[serde(flatten)]
    host: host::HostStats,
    #[serde(flatten)]
    storage: SystemStorageUsage,
}
