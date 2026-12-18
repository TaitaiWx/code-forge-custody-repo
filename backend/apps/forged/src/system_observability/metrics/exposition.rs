use std::{
    fmt::{self, Write},
    sync::atomic::Ordering,
};

use forged_store::{AuditSinkMetrics, DatabaseMetrics, MetricCounts};
use jiff::Timestamp;

use crate::VERSION;

use super::{
    BACKUP_MIRROR_FAILURES, LATENCY_BOUNDS, Process, RequestMetrics, STATUS_CLASSES, Snapshot,
};

pub(super) fn render(
    snapshot: &Snapshot,
    requests: RequestMetrics,
    local_workers: i64,
    uptime_seconds: u64,
    backup_interval: u64,
) -> String {
    let mut out = String::with_capacity(8 * 1024);
    metadata(
        &mut out,
        "build_info",
        "Build version and runtime (constant 1).",
        "gauge",
    );
    let _ = writeln!(
        out,
        "forged_build_info{{version=\"{}\",runtime=\"rust\"}} 1",
        label(VERSION)
    );
    gauge(
        &mut out,
        "uptime_seconds",
        "Forge HTTP service uptime in seconds.",
        uptime_seconds,
    );
    if let Some(stats) = forged_git::git_concurrency() {
        counter(
            &mut out,
            "git_io_pressure_samples_total",
            "Git admission samples with sustained cgroup I/O pressure.",
            forged_git::io_pressure_samples(),
        );
        for (name, stats) in ["git_pack", "git_receive", "git_pack_stream"]
            .into_iter()
            .zip(stats)
        {
            gauge(
                &mut out,
                &format!("{name}_limit"),
                "Current Git concurrency limit.",
                stats.limit,
            );
            gauge(
                &mut out,
                &format!("{name}_waiting"),
                "Git requests waiting for admission.",
                stats.waiting,
            );
            counter(
                &mut out,
                &format!("{name}_reductions_total"),
                "Applied reductions of the Git concurrency limit.",
                stats.reductions,
            );
            counter(
                &mut out,
                &format!("{name}_admissions_total"),
                "Git admission attempts ended, including cancellations and failures.",
                stats.attempts,
            );
            counter(
                &mut out,
                &format!("{name}_wait_seconds_total"),
                "Cumulative Git admission time in seconds.",
                stats.elapsed_us as f64 / 1e6,
            );
        }
    }
    let [
        memory,
        disk,
        fallbacks,
        timeouts,
        read,
        reused,
        chunks,
        batches,
    ] = crate::http::pack_metrics();
    counter(
        &mut out,
        "git_pack_stream_bytes_total",
        "Shared Git pack bytes yielded to HTTP, including partial responses.",
        forged_git::shared_pack_bytes(),
    );
    counter(
        &mut out,
        "git_pack_stream_timeouts_total",
        "Shared Git pack requests refused after the delivery queue deadline.",
        timeouts,
    );
    counter(
        &mut out,
        "git_pack_memory_responses_total",
        "HTTP Git responses served from shared memory.",
        memory,
    );
    counter(
        &mut out,
        "git_pack_disk_responses_total",
        "HTTP Git responses served from shared spool files.",
        disk,
    );
    counter(
        &mut out,
        "git_pack_spool_read_bytes_total",
        "Git response bytes loaded from spool files.",
        read,
    );
    counter(
        &mut out,
        "git_pack_spool_reused_bytes_total",
        "Git response bytes reused from live spool blocks.",
        reused,
    );
    counter(
        &mut out,
        "git_pack_spool_chunks_total",
        "Git response chunks successfully stored in spool files.",
        chunks,
    );
    counter(
        &mut out,
        "git_pack_spool_batches_total",
        "Completed batches of vectored Git spool writes.",
        batches,
    );
    counter(
        &mut out,
        "git_pack_spool_fallbacks_total",
        "Git packs returned to streaming after spool fallback.",
        fallbacks,
    );
    write_process(&mut out, &snapshot.process);
    write_request_metrics(&mut out, requests);
    write_database_metrics(&mut out, &snapshot.database, local_workers);
    gauge(
        &mut out,
        "last_backup_seconds",
        "Unix time of the newest local backup archive (0 = none).",
        snapshot.last_backup,
    );
    gauge(
        &mut out,
        "backup_interval_seconds",
        "Scheduled backup interval in seconds (0 = disabled).",
        backup_interval,
    );
    counter(
        &mut out,
        "backup_mirror_failed_total",
        "Failed off-site backup mirror transfers.",
        BACKUP_MIRROR_FAILURES.load(Ordering::Relaxed),
    );
    out
}

fn write_process(out: &mut String, process: &Process) {
    for (name, help, value) in [
        (
            "process_threads",
            "Number of operating system threads.",
            process.threads,
        ),
        (
            "process_resident_bytes",
            "Resident process memory in bytes.",
            process.resident_bytes,
        ),
        (
            "process_peak_resident_bytes",
            "Peak resident process memory in bytes.",
            process.peak_resident_bytes,
        ),
    ] {
        if let Some(value) = value {
            gauge(out, name, help, value);
        }
    }
}

fn write_request_metrics(out: &mut String, requests: RequestMetrics) {
    metadata(
        out,
        "http_requests_total",
        "HTTP requests served, grouped by status class.",
        "counter",
    );
    for (class, count) in STATUS_CLASSES.into_iter().zip(requests.classes) {
        let _ = writeln!(
            out,
            "forged_http_requests_total{{class=\"{class}\"}} {count}"
        );
    }
    metadata(
        out,
        "http_duration_ms",
        "HTTP request duration in milliseconds.",
        "histogram",
    );
    let mut count = 0;
    for (bound, bucket_count) in LATENCY_BOUNDS.into_iter().zip(requests.duration_buckets) {
        count += bucket_count;
        let _ = writeln!(
            out,
            "forged_http_duration_ms_bucket{{le=\"{bound}\"}} {count}"
        );
    }
    count += requests.duration_buckets[LATENCY_BOUNDS.len()];
    let _ = writeln!(out, "forged_http_duration_ms_bucket{{le=\"+Inf\"}} {count}");
    sample(out, "http_duration_ms_count", count);
    sample(out, "http_duration_ms_sum", requests.duration_sum);
    counter(
        out,
        "login_attempts_failed_total",
        "Rejected password or two-factor login attempts (401 or 429).",
        requests.failed_logins,
    );
}

fn write_database_metrics(out: &mut String, database: &DatabaseMetrics, local_workers: i64) {
    gauge(
        out,
        "db_pool_limit",
        "Maximum connections in the active database pool.",
        database.pool_limit,
    );
    gauge(
        out,
        "db_pool_size",
        "Open connections in the active database pool.",
        database.pool_size,
    );
    gauge(
        out,
        "db_pool_idle",
        "Idle connections in the active database pool.",
        database.pool_idle,
    );
    let MetricCounts {
        users,
        repositories,
        sessions,
        failed_webhooks,
        queued_pipelines,
        queued_local_jobs,
        active_jobs,
        queued_external_jobs,
        online_external_runners,
    } = database.counts;
    for (name, help, value) in [
        ("users", "Total users.", users),
        ("repos", "Total repositories.", repositories),
        ("active_sessions", "Unexpired session records.", sessions),
        (
            "ci_workers",
            "Configured local CI workers on this instance.",
            local_workers,
        ),
        (
            "ci_queue_depth",
            "Pipelines waiting for scheduler dispatch.",
            queued_pipelines,
        ),
        (
            "ci_active_jobs",
            "Jobs with an active lease across local and independent Runners.",
            active_jobs,
        ),
        (
            "ci_local_queued_jobs",
            "Jobs waiting for a local executor.",
            queued_local_jobs,
        ),
        (
            "ci_runner_queued_jobs",
            "Jobs waiting for an independent Runner.",
            queued_external_jobs,
        ),
        (
            "ci_runners_online",
            "Enabled independent Runners with a recent heartbeat.",
            online_external_runners,
        ),
    ] {
        gauge(out, name, help, value);
    }
    counter(
        out,
        "webhook_deliveries_failed_total",
        "Retained webhook deliveries that exhausted retries.",
        failed_webhooks,
    );
    write_audit_sinks(out, &database.audit_sinks);
}

fn write_audit_sinks(out: &mut String, sinks: &[AuditSinkMetrics]) {
    for (name, help, failed) in [
        (
            "audit_sink_last_ok_seconds",
            "Unix time of the last successful audit delivery (0 = none).",
            false,
        ),
        (
            "audit_sink_last_error_seconds",
            "Unix time of the last failed audit delivery (0 = none).",
            true,
        ),
    ] {
        metadata(out, name, help, "gauge");
        for sink in sinks {
            let time = if failed {
                &sink.last_err_at
            } else {
                &sink.last_ok_at
            };
            let timestamp = time.parse::<Timestamp>().map_or(0, |time| time.as_second());
            let _ = writeln!(
                out,
                "forged_{name}{{sink=\"{}\",kind=\"{}\"}} {timestamp}",
                sink.id,
                label(&sink.kind)
            );
        }
    }
}

fn gauge(out: &mut String, name: &str, help: &str, value: impl fmt::Display) {
    metadata(out, name, help, "gauge");
    sample(out, name, value);
}

fn counter(out: &mut String, name: &str, help: &str, value: impl fmt::Display) {
    metadata(out, name, help, "counter");
    sample(out, name, value);
}

fn metadata(out: &mut String, name: &str, help: &str, kind: &str) {
    let _ = writeln!(
        out,
        "# HELP forged_{name} {help}\n# TYPE forged_{name} {kind}"
    );
}

fn sample(out: &mut String, name: &str, value: impl fmt::Display) {
    let _ = writeln!(out, "forged_{name} {value}");
}

fn label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}
