mod dependency;
mod sast;

use std::{error::Error, sync::LazyLock, time::Duration};

use axum::{
    Json,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use forged_store::{CiScanReport, CiScanWrite};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use super::{RunnerService, api_error, artifacts::active_job, private_response};

const MAX_BODY_BYTES: usize = 8 << 20;
const MAX_STORED_FINDINGS: usize = 500;
static UPLOAD_CAPACITY: Semaphore = Semaphore::const_new(8);

#[derive(Clone, Copy)]
enum Format {
    Dependency,
    Sast,
}

impl Format {
    fn parse(self, data: &[u8]) -> Option<Report> {
        match self {
            Self::Dependency => dependency::parse(data),
            Self::Sast => sast::parse(data),
        }
    }

    fn invalid(self) -> &'static str {
        match self {
            Self::Dependency => {
                "expected an OSV-Scanner JSON report with a nonempty package inventory"
            }
            Self::Sast => "expected a Semgrep JSON or SARIF 2.1.0 report",
        }
    }

    fn too_large(self) -> &'static str {
        match self {
            Self::Dependency => "dependency report exceeds 8 MiB",
            Self::Sast => "SAST report exceeds 8 MiB",
        }
    }

    fn conflict(self) -> &'static str {
        match self {
            Self::Dependency => {
                "a different dependency report has already been accepted for this job"
            }
            Self::Sast => "a different SAST report has already been accepted for this job attempt",
        }
    }
}

enum Report {
    Dependency {
        package_count: i64,
        finding_count: i64,
        findings: String,
        inventory: String,
    },
    Sast {
        scanner: String,
        scanned_files: i64,
        complete: bool,
        finding_count: i64,
        findings: String,
    },
}

pub(super) async fn dependency(
    State(state): State<RunnerService>,
    headers: HeaderMap,
    request: Request,
) -> Result<Response, Response> {
    upload(state, headers, request, Format::Dependency).await
}

pub(super) async fn sast(
    State(state): State<RunnerService>,
    headers: HeaderMap,
    request: Request,
) -> Result<Response, Response> {
    upload(state, headers, request, Format::Sast).await
}

async fn upload(
    state: RunnerService,
    headers: HeaderMap,
    request: Request,
    format: Format,
) -> Result<Response, Response> {
    let (job_id, token) = active_job(&state, &headers).await?;
    state.allow_mutation().await?;
    let permit = UPLOAD_CAPACITY.try_acquire().map_err(|_| unavailable())?;
    let data = tokio::time::timeout(
        Duration::from_secs(60),
        to_bytes(request.into_body(), MAX_BODY_BYTES),
    )
    .await
    .map_err(|_| api_error(StatusCode::REQUEST_TIMEOUT, "scan report upload timed out"))?
    .map_err(|error| {
        if error
            .source()
            .is_some_and(|source| source.is::<http_body_util::LengthLimitError>())
        {
            api_error(StatusCode::PAYLOAD_TOO_LARGE, format.too_large())
        } else {
            api_error(StatusCode::BAD_REQUEST, "could not read scan report")
        }
    })?;
    let (_permit, report, digest) = tokio::task::spawn_blocking(move || {
        (permit, format.parse(&data), Sha256::digest(&data).into())
    })
    .await
    .map_err(|_| unavailable())?;
    let report =
        report.ok_or_else(|| api_error(StatusCode::UNPROCESSABLE_ENTITY, format.invalid()))?;
    let (input, summary) = match &report {
        Report::Dependency {
            package_count,
            finding_count,
            findings,
            inventory,
        } => (
            CiScanReport::Dependency {
                package_count: *package_count,
                finding_count: *finding_count,
                findings,
                inventory,
            },
            json!({"job_id": job_id, "package_count": package_count, "finding_count": finding_count}),
        ),
        Report::Sast {
            scanner,
            scanned_files,
            complete,
            finding_count,
            findings,
        } => (
            CiScanReport::Sast {
                scanner,
                scanned_files: *scanned_files,
                complete: *complete,
                finding_count: *finding_count,
                findings,
            },
            json!({"job_id": job_id, "scanner": scanner, "scanned_files": scanned_files, "complete": complete, "finding_count": finding_count}),
        ),
    };
    let status = match state
        .store
        .save_ci_scan_report(job_id, token, digest, input)
        .await
        .map_err(|_| unavailable())?
    {
        CiScanWrite::Created => StatusCode::CREATED,
        CiScanWrite::Unchanged => StatusCode::OK,
        CiScanWrite::Conflict => return Err(api_error(StatusCode::CONFLICT, format.conflict())),
        CiScanWrite::LeaseLost => {
            return Err(api_error(StatusCode::GONE, "job is no longer running"));
        }
        CiScanWrite::Maintenance => {
            return Err(api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Forge is in maintenance mode",
            ));
        }
    };
    Ok(private_response((status, Json(summary)).into_response()))
}

fn unavailable() -> Response {
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "could not store scan report",
    )
}

fn normalized_findings<T: Serialize>(findings: &[T]) -> Option<(i64, String)> {
    let count = findings.len();
    let stored = serde_json::to_string(&findings[..count.min(MAX_STORED_FINDINGS)]).ok()?;
    Some((count as i64, stored))
}

fn repo_relative(path: &str) -> Option<&str> {
    let path = path.strip_prefix("./").unwrap_or(path);
    (!path.contains([':', '\\']) && path.split('/').all(|part| !matches!(part, "" | "." | "..")))
        .then_some(path)
}

fn printable(value: &str) -> bool {
    static PRINTABLE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\A[\p{L}\p{M}\p{N}\p{P}\p{S} ]*\z")
            .expect("valid print character classes")
    });
    PRINTABLE.is_match(value)
}
