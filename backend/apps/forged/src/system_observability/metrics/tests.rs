use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, FileTimes},
    time::{Duration, UNIX_EPOCH},
};

use axum::http::StatusCode;
use forged_store::{AuditSinkMetrics, DatabaseMetrics, MetricCounts};
use regex::Regex;
use serde::Deserialize;

use super::{
    BACKUP_MIRROR_FAILURES, EMPTY_REQUESTS, Process, Snapshot, backup_mirror_failed, exposition,
};
use crate::backup::catalog::latest_archive;

#[derive(Deserialize)]
struct AlertFile {
    groups: Vec<AlertGroup>,
}

#[derive(Deserialize)]
struct AlertGroup {
    rules: Vec<Query>,
}

#[derive(Deserialize)]
struct Dashboard {
    panels: Vec<Panel>,
}

#[derive(Deserialize)]
struct Panel {
    #[serde(default)]
    targets: Vec<Query>,
}

#[derive(Deserialize)]
struct Query {
    expr: String,
}

fn snapshot(last_backup: u64) -> Snapshot {
    Snapshot {
        database: DatabaseMetrics {
            pool_limit: 8,
            pool_size: 5,
            pool_idle: 3,
            counts: MetricCounts {
                users: 1,
                repositories: 2,
                sessions: 1,
                failed_webhooks: 0,
                queued_pipelines: 0,
                queued_local_jobs: 0,
                active_jobs: 0,
                queued_external_jobs: 1,
                online_external_runners: 0,
            },
            audit_sinks: vec![AuditSinkMetrics {
                id: 42,
                kind: "webhook".to_owned(),
                last_ok_at: String::new(),
                last_err_at: "2025-01-01T00:00:00Z".to_owned(),
            }],
        },
        process: Process {
            threads: Some(1),
            resident_bytes: Some(4096),
            peak_resident_bytes: Some(8192),
        },
        last_backup,
    }
}

fn samples(exposition: &str) -> BTreeMap<&str, &str> {
    let mut samples = BTreeMap::new();
    for line in exposition
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let (series, value) = line.rsplit_once(' ').expect("sample must have a value");
        assert!(
            samples.insert(series, value).is_none(),
            "duplicate sample {series}"
        );
    }
    samples
}

#[test]
fn alerts_and_dashboard_query_metrics_exported_by_rust() -> anyhow::Result<()> {
    let deploy = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../deploy");
    let alerts: AlertFile =
        yaml_serde::from_slice(&fs::read(deploy.join("prometheus-alerts.yml"))?)?;
    let grafana: Dashboard =
        serde_json::from_slice(&fs::read(deploy.join("grafana-dashboard.json"))?)?;
    let metric_name = Regex::new(r"\bforged_[a-z0-9_]+\b")?;
    let expressions = alerts
        .groups
        .iter()
        .flat_map(|group| &group.rules)
        .chain(grafana.panels.iter().flat_map(|panel| &panel.targets));
    let expected: BTreeSet<_> = expressions
        .flat_map(|query| metric_name.find_iter(&query.expr))
        .map(|name| name.as_str())
        .collect();
    assert!(
        !expected.is_empty(),
        "the deployment rules and dashboard contain no Forge queries"
    );
    let body = exposition::render(&snapshot(0), EMPTY_REQUESTS, 0, 10, 0);
    let samples = samples(&body);
    assert_eq!(samples["forged_db_pool_limit"], "8");
    assert_eq!(samples["forged_db_pool_size"], "5");
    assert_eq!(samples["forged_db_pool_idle"], "3");
    let exported: BTreeSet<_> = samples
        .keys()
        .map(|&name| name.split_once('{').map_or(name, |(metric, _)| metric))
        .collect();
    let missing: Vec<_> = expected.difference(&exported).collect();
    assert!(
        missing.is_empty(),
        "deployment queries reference missing metrics: {missing:?}"
    );
    Ok(())
}

#[test]
fn counts_login_failures_and_exports_cumulative_latency() {
    let mut requests = EMPTY_REQUESTS;
    for (status, duration_ms, login) in [
        (StatusCode::UNAUTHORIZED, 5, true),
        (StatusCode::TOO_MANY_REQUESTS, 2000, true),
        (StatusCode::UNAUTHORIZED, 26, false),
        (StatusCode::OK, 1, true),
        (StatusCode::BAD_GATEWAY, 2001, false),
    ] {
        requests.observe(status, Duration::from_millis(duration_ms), login);
    }
    let body = exposition::render(&snapshot(0), requests, 0, 10, 0);
    let samples = samples(&body);
    assert_eq!(samples["forged_login_attempts_failed_total"], "2");
    assert_eq!(samples[r#"forged_http_requests_total{class="4xx"}"#], "3");
    assert_eq!(samples[r#"forged_http_requests_total{class="5xx"}"#], "1");
    assert_eq!(samples[r#"forged_http_duration_ms_bucket{le="5"}"#], "2");
    assert_eq!(samples[r#"forged_http_duration_ms_bucket{le="2000"}"#], "4");
    assert_eq!(samples[r#"forged_http_duration_ms_bucket{le="+Inf"}"#], "5");
    assert_eq!(samples["forged_http_duration_ms_count"], "5");
    assert_eq!(samples["forged_http_duration_ms_sum"], "4033");
    for metric in ["bytes_total", "timeouts_total"] {
        let name = format!("forged_git_pack_stream_{metric}");
        assert!(samples[name.as_str()].parse::<u64>().is_ok());
    }
    for operation in ["pack", "receive", "pack_stream"] {
        for metric in ["limit", "waiting", "admissions_total", "wait_seconds_total"] {
            let name = format!("forged_git_{operation}_{metric}");
            assert!(samples[name.as_str()].parse::<f64>().unwrap() >= 0.0);
        }
    }
}

#[test]
fn reports_newest_archive_and_audit_failure_per_sink() -> anyhow::Result<()> {
    let backups = tempfile::tempdir()?;
    for (name, seconds) in [
        ("forged-latest.tar.gz.enc", 200),
        ("forged-earlier.tar.gz", 100),
        ("unrelated.txt", 300),
    ] {
        File::create(backups.path().join(name))?
            .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(seconds)))?;
    }
    let current = latest_archive(backups.path())?.expect("find most recent Forge archive");
    let timestamp = current.modified.duration_since(UNIX_EPOCH)?.as_secs();
    let body = exposition::render(&snapshot(timestamp), EMPTY_REQUESTS, 0, 10, 21600);
    let samples = samples(&body);
    assert_eq!(samples["forged_last_backup_seconds"], "200");
    assert_eq!(samples["forged_backup_interval_seconds"], "21600");
    assert_eq!(
        samples[r#"forged_audit_sink_last_ok_seconds{sink="42",kind="webhook"}"#],
        "0"
    );
    assert_eq!(
        samples[r#"forged_audit_sink_last_error_seconds{sink="42",kind="webhook"}"#],
        "1735689600"
    );
    Ok(())
}

#[test]
fn exports_backup_mirror_failures_as_a_counter() {
    use std::sync::atomic::Ordering;

    let before = BACKUP_MIRROR_FAILURES.load(Ordering::Relaxed);
    backup_mirror_failed();
    let body = exposition::render(&snapshot(0), EMPTY_REQUESTS, 0, 10, 0);
    assert!(body.contains("# TYPE forged_backup_mirror_failed_total counter\n"));
    let expected = (before + 1).to_string();
    assert_eq!(
        samples(&body)["forged_backup_mirror_failed_total"],
        expected.as_str()
    );
}
