use std::{
    collections::BTreeMap,
    env,
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    thread,
    time::Duration,
};

use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use serde_json::json;
use tempfile::Builder;
use tokio::{task, time};

const DATABASE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum DatabaseStatus {
    Ready,
    ReadOnly,
    Unavailable,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum DeploymentReadiness {
    InfrastructureOnly,
    Serving,
}

type DatabaseProbe = Pin<Box<dyn Future<Output = DatabaseStatus> + Send>>;
type DatabaseCheck = Arc<dyn Fn() -> DatabaseProbe + Send + Sync>;

#[derive(Clone)]
pub struct HealthState {
    data_dir: PathBuf,
    push_journal_dir: Option<PathBuf>,
    version: &'static str,
    readiness: DeploymentReadiness,
    check_database: DatabaseCheck,
}

impl HealthState {
    /// The database check should use the same pool as application requests.
    /// PostgreSQL must check whether the current session can accept writes.
    pub fn new<Fut>(
        data_dir: PathBuf,
        push_journal_dir: Option<PathBuf>,
        version: &'static str,
        readiness: DeploymentReadiness,
        check_database: impl Fn() -> Fut + Send + Sync + 'static,
    ) -> Self
    where
        Fut: Future<Output = DatabaseStatus> + Send + 'static,
    {
        Self {
            data_dir,
            push_journal_dir,
            version,
            readiness,
            check_database: Arc::new(move || Box::pin(check_database())),
        }
    }

    async fn database_status(&self) -> DatabaseStatus {
        time::timeout(DATABASE_TIMEOUT, (self.check_database)())
            .await
            .unwrap_or(DatabaseStatus::Unavailable)
    }
}

pub fn router(state: HealthState) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/healthz", get(livez))
        .route("/livez", get(livez))
        .route("/readyz", get(readyz))
        .with_state(state)
}

async fn livez() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "ok\n",
    )
}

async fn health(State(state): State<HealthState>) -> impl IntoResponse {
    let (database, git) = tokio::join!(
        state.database_status(),
        task::spawn_blocking(|| executable_in_path("git"))
    );
    let db_ready = database == DatabaseStatus::Ready;
    let status = if db_ready && state.readiness == DeploymentReadiness::Serving {
        "ok"
    } else {
        "degraded"
    };
    Json(json!({
        "status": status,
        "db": db_ready,
        "version": state.version,
        "runtime": "rust",
        // These two keys remain for web clients that read the Go payload.
        "go_version": "n/a",
        "goroutines": 0,
        "num_cpu": thread::available_parallelism().map_or(1, usize::from),
        "git_present": git.unwrap_or(false),
    }))
}

async fn readyz(State(state): State<HealthState>) -> impl IntoResponse {
    let data_dir = state.data_dir.clone();
    let push_journal_dir = state.push_journal_dir.clone();
    let (database, checks) = tokio::join!(
        state.database_status(),
        task::spawn_blocking(move || check_host(&data_dir, push_journal_dir.as_deref()))
    );

    let mut checks =
        checks.unwrap_or_else(|_| BTreeMap::from([("host", "fail: unavailable".into())]));
    checks.insert(
        "db",
        match database {
            DatabaseStatus::Ready => "ok",
            DatabaseStatus::ReadOnly => "fail: read-only",
            DatabaseStatus::Unavailable => "fail: unavailable",
        }
        .into(),
    );
    if state.readiness == DeploymentReadiness::InfrastructureOnly {
        checks.insert("service", "fail: application server not enabled".into());
    }
    let ready = checks.values().all(|status| status == "ok");
    let (code, status) = if ready {
        (StatusCode::OK, "ready")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "not ready")
    };
    (code, Json(json!({ "status": status, "checks": checks })))
}

fn check_host(data_dir: &Path, push_journal_dir: Option<&Path>) -> BTreeMap<&'static str, String> {
    let mut checks = BTreeMap::new();
    for (key, name) in [("git_cli", "git"), ("curl_cli", "curl")] {
        let status = if executable_in_path(name) {
            "ok"
        } else {
            "fail: not in PATH"
        };
        checks.insert(key, status.into());
    }
    if let Some(dir) = push_journal_dir {
        let status = if probe_directory(dir, ".pending-probe-").is_ok() {
            "ok"
        } else {
            "fail: unavailable"
        };
        checks.insert("git_push_journal", status.into());
    }
    if !data_dir.as_os_str().is_empty() {
        let status = match probe_directory(data_dir, ".readyz-probe-") {
            Ok(()) => "ok".into(),
            Err(error) => format!("fail: {error}"),
        };
        checks.insert("data_dir_writable", status);
    }
    checks
}

pub fn probe_directory(dir: &Path, prefix: &str) -> io::Result<()> {
    Builder::new().prefix(prefix).tempfile_in(dir)?.close()
}

pub fn executable_in_path(name: &str) -> bool {
    env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path)
            .find(|dir| is_executable(&dir.join(name)))
            .is_some_and(|dir| dir.is_absolute())
    })
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    if !path.is_file() {
        return false;
    }
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // The owned CString remains live for the duration of the syscall.
    unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) == 0 }
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file() || path.with_extension("exe").is_file()
}
