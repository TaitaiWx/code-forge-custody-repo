use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use forged_git::{lock_repository_merge_queue, lock_repository_receive_policy};
use forged_store::{Identity, Runner, RunnerAuditContext, RunnerScope, RunnerScopeAccess, Store};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::Config;

use super::super::write_auth;
use super::{api_error, private_response, read_json, security_headers, store_unavailable};

const MANAGE_BODY_LIMIT: usize = 64 * 1024;
const POLICY_LOCK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct Management {
    store: Store,
    repositories: Arc<PathBuf>,
    public_url: Arc<str>,
}

pub(in crate::http) fn router(store: Store, config: &Config) -> Router {
    Router::new()
        .route("/api/runners", get(list).post(create))
        .route("/api/runners/{id}", delete(revoke))
        .layer(axum::middleware::map_response(security_headers))
        .with_state(Management {
            store,
            repositories: Arc::new(config.repos_dir()),
            public_url: Arc::from(config.public_url.as_str()),
        })
}

#[derive(Deserialize)]
struct Filters {
    repo_id: Option<String>,
    org_id: Option<String>,
}

async fn list(
    State(state): State<Management>,
    Query(filters): Query<Filters>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, credential) = state.authenticate(&headers).await?;
    let repo_filter = filters.repo_id.as_deref().filter(|id| !id.is_empty());
    let org_filter = filters.org_id.as_deref().filter(|id| !id.is_empty());
    let scope = match (repo_filter, org_filter) {
        (None, Some(org)) => RunnerScope {
            repo_id: None,
            org_id: Some(positive_id(org, "specify a valid org_id without repo_id")?),
        },
        (Some(repo), None) => RunnerScope {
            repo_id: Some(
                repo.parse()
                    .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid repo_id"))?,
            ),
            org_id: None,
        },
        (None, None) => RunnerScope::default(),
        (Some(_), Some(_)) => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "specify a valid org_id without repo_id",
            ));
        }
    };
    let access = state.scope_access(&actor, &scope).await?;
    let _policy = if let Some(repo_id) = scope.repo_id {
        if !access.can_read {
            return Err(api_error(StatusCode::FORBIDDEN, "repo not visible"));
        }
        let held =
            lock_repository_receive_policy(&state.repositories, repo_id, POLICY_LOCK_TIMEOUT)
                .await
                .map_err(|_| policy_busy())?;
        if !state.scope_access(&actor, &scope).await?.can_read {
            return Err(api_error(StatusCode::FORBIDDEN, "repo not visible"));
        }
        Some(held)
    } else {
        if !access.can_admin {
            let message = if scope.org_id.is_some() {
                "organization administration required"
            } else {
                "specify repo_id or org_id, or be admin"
            };
            return Err(api_error(StatusCode::FORBIDDEN, message));
        }
        None
    };

    // The listing repeats the authorization predicate in the same statement
    // that reads runners. A concurrent role change cannot expose new rows.
    let runners = state
        .store
        .list_runners_for_actor(&scope, actor.id)
        .await
        .map_err(store_unavailable)?;
    let body = runners.iter().map(RunnerDto::from).collect::<Vec<_>>();
    let response = private_response(Json(body).into_response());
    if credential == write_auth::Credential::Session {
        write_auth::seed_cookie(&headers, &state.public_url, response)
    } else {
        Ok(response)
    }
}

#[derive(Deserialize)]
struct CreateRequest {
    name: Option<String>,
    labels: Option<Vec<Option<String>>>,
    scope: Option<String>,
    repo_id: Option<i64>,
    org_id: Option<i64>,
}

async fn create(State(state): State<Management>, request: Request) -> Result<Response, Response> {
    let (actor, credential) = state.authenticate(request.headers()).await?;
    write_auth::require_mutation(&state.store, &actor, credential, request.headers()).await?;
    let metadata = AuditMetadata::from_request(&request);
    let req: CreateRequest = read_json(request, MANAGE_BODY_LIMIT).await?;
    let name = req.name.as_deref().unwrap_or_default().trim();
    let labels = req
        .labels
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    if name.is_empty() {
        return Err(api_error(StatusCode::BAD_REQUEST, "name required"));
    }
    if name.contains('\0') || labels.iter().any(|label| label.contains('\0')) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid runner name or labels",
        ));
    }
    let scope = requested_scope(
        req.scope.as_deref().unwrap_or_default(),
        req.repo_id,
        req.org_id,
    )?;

    let normalized = labels
        .iter()
        .map(|label| forged_store::normalize_runner_label(label))
        .collect::<Vec<_>>();
    let target = Runner::target_labels(&normalized).map_err(|_| {
        api_error(
            StatusCode::BAD_REQUEST,
            "expected self-hosted, one executor, OS and architecture",
        )
    })?;
    if target.is_some_and(|s| !s.starts_with("cocoon,")) && scope.repo_id.is_none() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "host runners require repository scope",
        ));
    }
    state.check_creation_access(&actor, &scope).await?;
    let _policy = if let Some(repo_id) = scope.repo_id {
        let held = lock_repository_merge_queue(&state.repositories, repo_id, POLICY_LOCK_TIMEOUT)
            .await
            .map_err(|_| policy_busy())?;
        state.check_creation_access(&actor, &scope).await?;
        Some(held)
    } else {
        None
    };
    let (runner, token) = state
        .store
        .create_runner_audited(scope, name, &labels, &metadata.for_actor(&actor))
        .await
        .map_err(|_| api_error(StatusCode::SERVICE_UNAVAILABLE, "could not create runner"))?
        .ok_or_else(permission_denied)?;
    Ok(private_response(
        (
            StatusCode::CREATED,
            Json(json!({
                "runner": RunnerDto::from(&runner),
                "token": token,
                "token_note": "shown only once; store it securely",
            })),
        )
            .into_response(),
    ))
}

async fn revoke(
    State(state): State<Management>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let (actor, credential) = state.authenticate(request.headers()).await?;
    write_auth::require_mutation(&state.store, &actor, credential, request.headers()).await?;
    let id = positive_id(&id, "invalid id")?;
    let target = state
        .store
        .runner_by_id(id)
        .await
        .map_err(store_unavailable)?
        .ok_or_else(runner_not_found)?;
    let scope = RunnerScope {
        repo_id: target.repo_id,
        org_id: target.org_id,
    };
    if !state.scope_access(&actor, &scope).await?.can_admin {
        return Err(permission_denied());
    }
    let _policy = if let Some(repo_id) = scope.repo_id {
        let held = lock_repository_merge_queue(&state.repositories, repo_id, POLICY_LOCK_TIMEOUT)
            .await
            .map_err(|_| policy_busy())?;
        if !state.scope_access(&actor, &scope).await?.can_admin {
            return Err(permission_denied());
        }
        Some(held)
    } else {
        None
    };
    let metadata = AuditMetadata::from_request(&request);
    if !state
        .store
        .delete_runner_audited(id, &scope, &metadata.for_actor(&actor))
        .await
        .map_err(|_| api_error(StatusCode::SERVICE_UNAVAILABLE, "could not delete runner"))?
    {
        return Err(runner_not_found());
    }
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

impl Management {
    async fn authenticate(
        &self,
        headers: &HeaderMap,
    ) -> Result<(Identity, write_auth::Credential), Response> {
        write_auth::identify(&self.store, headers)
            .await?
            .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))
    }

    async fn scope_access(
        &self,
        actor: &Identity,
        scope: &RunnerScope,
    ) -> Result<RunnerScopeAccess, Response> {
        if scope.repo_id.is_none() && scope.org_id.is_none() && !actor.is_admin {
            return Err(api_error(
                StatusCode::FORBIDDEN,
                "instance runners require admin",
            ));
        }
        self.store
            .runner_scope_access(actor.id, scope)
            .await
            .map_err(store_unavailable)
    }

    async fn check_creation_access(
        &self,
        actor: &Identity,
        scope: &RunnerScope,
    ) -> Result<(), Response> {
        let access = self.scope_access(actor, scope).await?;
        if scope.repo_id.is_some() && (!access.scope_exists || !access.is_active) {
            return Err(api_error(StatusCode::NOT_FOUND, "repo not found"));
        }
        if !access.can_admin {
            let message = if scope.repo_id.is_some() {
                "repository administration required"
            } else if scope.org_id.is_some() {
                "organization administration required"
            } else {
                "instance runners require admin"
            };
            return Err(api_error(StatusCode::FORBIDDEN, message));
        }
        if !access.scope_exists {
            return Err(api_error(StatusCode::NOT_FOUND, "organization not found"));
        }
        Ok(())
    }
}

fn requested_scope(
    scope: &str,
    repo_id: Option<i64>,
    org_id: Option<i64>,
) -> Result<RunnerScope, Response> {
    match scope {
        "" | "instance" if repo_id.is_none() && org_id.is_none() => Ok(RunnerScope::default()),
        "repo" if org_id.is_none() && repo_id.is_some_and(|id| id > 0) => {
            Ok(RunnerScope { repo_id, org_id })
        }
        "org" if repo_id.is_none() && org_id.is_some_and(|id| id > 0) => {
            Ok(RunnerScope { repo_id, org_id })
        }
        "" | "instance" => Err(api_error(
            StatusCode::BAD_REQUEST,
            "instance runners take neither repo_id nor org_id",
        )),
        "repo" => Err(api_error(
            StatusCode::BAD_REQUEST,
            "scope=repo requires only repo_id",
        )),
        "org" => Err(api_error(
            StatusCode::BAD_REQUEST,
            "scope=org requires only org_id",
        )),
        _ => Err(api_error(
            StatusCode::BAD_REQUEST,
            "scope must be one of: instance, repo, org",
        )),
    }
}

struct AuditMetadata {
    ip: String,
    user_agent: String,
}

impl AuditMetadata {
    fn from_request(request: &Request) -> Self {
        let ip = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(peer)| peer.ip().to_string())
            .unwrap_or_default();
        let user_agent = request
            .headers()
            .get(header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        Self { ip, user_agent }
    }

    fn for_actor<'a>(&'a self, actor: &'a Identity) -> RunnerAuditContext<'a> {
        RunnerAuditContext {
            actor_id: actor.id,
            actor_name: &actor.username,
            ip: &self.ip,
            user_agent: &self.user_agent,
        }
    }
}

#[derive(Serialize)]
struct RunnerDto<'a> {
    id: i64,
    name: &'a str,
    labels: Option<&'a [String]>,
    online: bool,
    created_at: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    repo_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    org_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_seen: Option<&'a str>,
    #[serde(skip_serializing_if = "str::is_empty")]
    disabled_reason: &'a str,
}

impl<'a> From<&'a Runner> for RunnerDto<'a> {
    fn from(runner: &'a Runner) -> Self {
        Self {
            id: runner.id,
            name: &runner.name,
            labels: (!runner.labels.is_empty()).then_some(runner.labels.as_slice()),
            online: runner.is_online(),
            created_at: &runner.created_at,
            repo_id: runner.repo_id,
            org_id: runner.org_id,
            last_seen: runner.last_seen.as_deref(),
            disabled_reason: &runner.disabled_reason,
        }
    }
}

fn positive_id(value: &str, message: &'static str) -> Result<i64, Response> {
    value
        .parse()
        .ok()
        .filter(|&id| id > 0)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, message))
}

fn permission_denied() -> Response {
    api_error(StatusCode::FORBIDDEN, "permission denied")
}

fn runner_not_found() -> Response {
    api_error(StatusCode::NOT_FOUND, "runner not found")
}

fn policy_busy() -> Response {
    api_error(StatusCode::SERVICE_UNAVAILABLE, "repository policy is busy")
}
