use std::{net::SocketAddr, time::Duration};

use anyhow::Context;
use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, Query, Request, State},
    http::{HeaderMap, StatusCode, header::RETRY_AFTER},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use forged_git::{
    MergeCandidateError, MergeDriverPolicy, QueueCandidateRequest, ReadRepository,
    fork_snapshot_branch, valid_stored_branch_name,
};
use forged_store::{
    AccountCredential, CiRequestContext, CodeownerRequirements, Identity, MergeQueueError,
    MergeQueueSetting, PipelineControlError, PullRequest, QueueMergeCandidate, ReadableRepository,
    Repository, RunnerScope,
};
use serde::Deserialize;
use tokio::time::timeout;

use crate::{git_access::LOCK_TIMEOUT, push_ci::validate_merge_queue_workflow};

use super::super::{
    api_error, private_response, read_json, repository::RepositoryState, write_auth,
};

use super::{
    codeowners::{requirements_for_result, unavailable_for_merge},
    git::git_output,
    merge::publication_error,
    merge_blocked,
};

mod worker;
pub(super) use super::super::git_changes::target_is_advertised_default;
pub(crate) use worker::run as run_merge_queue;

const QUEUE_GIT_TIMEOUT: Duration = Duration::from_secs(15);

pub(super) fn read_router() -> Router<RepositoryState> {
    Router::new().route("/api/repos/{owner}/{name}/merge-queue", get(list))
}

pub(super) fn write_router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/repos/{owner}/{name}/merge-queue", put(configure))
        .route(
            "/api/repos/{owner}/{name}/prs/{number}/merge-queue",
            put(enqueue).delete(remove),
        )
        .route(
            "/api/repos/{owner}/{name}/pulls/{number}/merge-queue",
            put(enqueue).delete(remove),
        )
}

#[derive(Deserialize)]
struct ListQuery {
    branch: Option<String>,
}

async fn list(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, _) = state.authorize(&headers, &owner, &name, false).await?;
    let response = match query.branch.as_deref().filter(|branch| !branch.is_empty()) {
        Some(branch) => Json(
            state
                .store
                .list_merge_queue(repo.id, branch)
                .await
                .map_err(unavailable)?,
        )
        .into_response(),
        None => Json(
            state
                .store
                .merge_queue_settings(repo.id)
                .await
                .map_err(unavailable)?,
        )
        .into_response(),
    };
    Ok(private_response(response))
}

#[derive(Deserialize)]
struct ConfigureQueue {
    branch: String,
    #[serde(default)]
    workflow: String,
    dependency_scan_job: Option<String>,
    sast_scan_job: Option<String>,
}

async fn configure(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let authorized = QueueIdentity::from_request(&state, &request).await?;
    let data = read_json::<ConfigureQueue>(request, 8192).await?;
    if !valid_stored_branch_name(&data.branch) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "a valid target branch is required",
        ));
    }
    let repo = state
        .lookup(&owner, &name, Some(authorized.actor.id), false)
        .await?;
    let access = state
        .store
        .runner_scope_access(
            authorized.actor.id,
            &RunnerScope {
                repo_id: Some(repo.id),
                org_id: None,
            },
        )
        .await
        .map_err(unavailable)?;
    if !access.can_admin {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "repository administrator required",
        ));
    }
    let _queue = lock(&state, repo.id).await?;
    let (repo, git) = state
        .open_authorized(repo, Some(authorized.actor.id), false)
        .await?;
    let current = state
        .store
        .merge_queue_setting(repo.id, &data.branch)
        .await
        .map_err(unavailable)?;
    let scan_job = |requested: Option<String>, current: String| {
        requested
            .map(|job| job.trim().to_owned())
            .unwrap_or_else(|| {
                if data.workflow.is_empty() {
                    String::new()
                } else {
                    current
                }
            })
    };
    let setting = MergeQueueSetting {
        branch: data.branch,
        dependency_scan_job: scan_job(data.dependency_scan_job, current.dependency_scan_job),
        sast_scan_job: scan_job(data.sast_scan_job, current.sast_scan_job),
        workflow: data.workflow,
    };
    for (job, error) in [
        (
            &setting.dependency_scan_job,
            "a required dependency scan job must belong to the validation workflow",
        ),
        (
            &setting.sast_scan_job,
            "a required SAST scan job must belong to the validation workflow",
        ),
    ] {
        if !job.is_empty() && (job.len() > 128 || setting.workflow.is_empty()) {
            return Err(api_error(StatusCode::BAD_REQUEST, error));
        }
    }
    if !setting.workflow.is_empty() {
        let receive = state
            .receive
            .as_ref()
            .filter(|_| !repo.is_archived)
            .ok_or_else(|| {
                api_error(
                    StatusCode::CONFLICT,
                    "merge queue requires an active repository, CI and the Git journal",
                )
            })?;
        let base = git
            .resolve_stored_branch_commit(&setting.branch)
            .await
            .map_err(unavailable)?
            .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "target branch does not exist"))?;
        verify_workflow(&git, &base, &setting, false, StatusCode::BAD_REQUEST).await?;
        git.check_merge_queue_support(&base, receive.merge_drivers())
            .await
            .map_err(|error| {
                if error.is::<MergeCandidateError>() {
                    return publication_error(error);
                }
                eprintln!(
                    "merge queue preflight failed for repository {}: {error:#}",
                    repo.id
                );
                api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "merge queue requires Git 2.38 or later and writable staging storage",
                )
            })?;
    }
    state
        .store
        .configure_pull_request_queue(
            &repo,
            authorized.account_credential()?,
            &authorized.audit(),
            &setting,
        )
        .await
        .map_err(queue_error)?;
    Ok(private_response(Json(setting).into_response()))
}

async fn enqueue(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    request: Request,
) -> Result<Response, Response> {
    let authorized = QueueIdentity::from_request(&state, &request).await?;
    let (repo, pr) = super::load(&state, &authorized.headers, &owner, &name, number).await?;
    let _queue = lock(&state, repo.id).await?;
    let (repo, git) = state
        .open_authorized(repo, Some(authorized.actor.id), false)
        .await?;
    if !repo.can_write {
        return Err(api_error(StatusCode::FORBIDDEN, "write access required"));
    }
    let pr = state
        .store
        .pull_request(repo.id, pr.number)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "pull request not found"))?;
    let setting = state
        .store
        .merge_queue_setting(repo.id, &pr.target_branch)
        .await
        .map_err(unavailable)?;
    if pr.state != "open"
        || pr.is_draft
        || repo.is_archived
        || setting.workflow.is_empty()
        || pr.source_branch == pr.target_branch
    {
        return Err(queue_error(MergeQueueError::NotReady));
    }
    let receive = state
        .receive
        .as_ref()
        .ok_or_else(|| queue_error(MergeQueueError::NotReady))?;
    let approval_root = state
        .store
        .push_approval_root(repo.id)
        .await
        .map_err(unavailable)?;
    let _approval = if let Some(root) = approval_root {
        Some(
            forged_git::lock_repository_approval_policy(state.repositories(), root, LOCK_TIMEOUT)
                .await
                .map_err(unavailable)?,
        )
    } else {
        None
    };
    let head = git
        .resolve_pull_request_head(&pr.source_branch, pr.source_repo_id)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::CONFLICT, "source branch does not exist"))?;
    let base = git
        .resolve_stored_branch_commit(&pr.target_branch)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::CONFLICT, "target branch does not exist"))?;
    if state
        .store
        .latest_merge_queue_entry(repo.id, pr.id)
        .await
        .map_err(unavailable)?
        .is_some_and(|entry| entry.is_active() && entry.candidate_sha == base)
    {
        return Err(queue_error(MergeQueueError::AlreadyPublished));
    }
    let advertised_default = target_is_advertised_default(&git, &pr.target_branch)
        .await
        .map_err(unavailable)?;
    let _fork_location = verify_source_fork(&state, &repo, &pr, &head).await?;
    verify_workflow(
        &git,
        &base,
        &setting,
        pr.source_repo_id.is_some(),
        StatusCode::CONFLICT,
    )
    .await?;
    let protection = state
        .store
        .merge_review_protection(repo.id, &pr.target_branch)
        .await
        .map_err(unavailable)?;
    let requirements = if protection.require_codeowner_review {
        Some(
            codeowner_requirements(
                &git,
                &base,
                &head,
                &authorized.actor,
                receive.merge_drivers(),
            )
            .await?,
        )
    } else {
        None
    };
    let entry = state
        .store
        .enqueue_pull_request_merge(
            &repo,
            authorized.account_credential()?,
            &authorized.audit(),
            QueueMergeCandidate {
                request: &pr,
                head: &head,
                advertised_default,
                approval_root,
                codeowners: requirements.as_ref(),
                workflow: &setting.workflow,
            },
        )
        .await
        .map_err(queue_error)?;
    Ok(private_response(
        (StatusCode::ACCEPTED, Json(entry)).into_response(),
    ))
}

async fn remove(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    request: Request,
) -> Result<Response, Response> {
    let authorized = QueueIdentity::from_request(&state, &request).await?;
    let (repo, pr) = super::load(&state, &authorized.headers, &owner, &name, number).await?;
    let _queue = lock(&state, repo.id).await?;
    let (repo, git) = state
        .open_authorized(repo, Some(authorized.actor.id), false)
        .await?;
    let entry = state
        .store
        .latest_merge_queue_entry(repo.id, pr.id)
        .await
        .map_err(unavailable)?;
    let head = if let Some(entry) = entry
        .as_ref()
        .filter(|entry| entry.is_active() && !entry.candidate_sha.is_empty())
    {
        let head = git
            .resolve_stored_branch_commit(&entry.target_branch)
            .await
            .map_err(unavailable)?
            .unwrap_or_default();
        Some((entry.target_branch.as_str(), head))
    } else {
        None
    };
    state
        .store
        .remove_queued_pull_request(
            &repo,
            authorized.account_credential()?,
            &authorized.audit(),
            &pr,
            head.as_ref().map(|(branch, head)| (*branch, head.as_str())),
        )
        .await
        .map_err(queue_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

pub(super) struct ForkSource {
    pub(super) git: ReadRepository,
    pub(super) catalog: Repository,
    pub(super) head: String,
}

pub(super) async fn verify_source_fork(
    state: &RepositoryState,
    target: &ReadableRepository,
    pr: &PullRequest,
    expected_head: &str,
) -> Result<Option<ForkSource>, Response> {
    let source = source_fork(state, target, pr).await?;
    verify_fork_head(source.as_ref(), expected_head)?;
    Ok(source)
}

pub(super) async fn source_fork(
    state: &RepositoryState,
    target: &ReadableRepository,
    pr: &PullRequest,
) -> Result<Option<ForkSource>, Response> {
    let Some(id) = pr.source_repo_id else {
        return Ok(None);
    };
    let missing = || {
        api_error(
            StatusCode::CONFLICT,
            "fork source repository or branch is no longer available",
        )
    };
    let branch = fork_snapshot_branch(&pr.source_branch, id)
        .filter(|_| id != target.id)
        .ok_or_else(missing)?;
    let location = forged_git::lock_repository_for_read(state.repositories(), id, LOCK_TIMEOUT)
        .await
        .map_err(unavailable)?;
    // This is an internal source freshness check for a PR already accepted on
    // the target. No private source metadata or objects enter the response.
    let catalog = state
        .store
        .repository_by_id(id)
        .await
        .map_err(unavailable)?
        .ok_or_else(missing)?;
    let source = location
        .open(&catalog.namespace, &catalog.name)
        .await
        .map_err(unavailable)?
        .ok_or_else(missing)?;
    let head = source
        .resolve_branch_commit(branch)
        .await
        .map_err(unavailable)?
        .ok_or_else(missing)?;
    Ok(Some(ForkSource {
        git: source,
        catalog,
        head,
    }))
}

pub(super) fn verify_fork_head(
    source: Option<&ForkSource>,
    expected_head: &str,
) -> Result<(), Response> {
    if source.is_some_and(|source| source.head != expected_head) {
        return Err(api_error(
            StatusCode::CONFLICT,
            "fork branch changed; refresh the pull request and review its current commit",
        ));
    }
    Ok(())
}

async fn verify_workflow(
    git: &ReadRepository,
    base: &str,
    setting: &MergeQueueSetting,
    from_fork: bool,
    failure: StatusCode,
) -> Result<(), Response> {
    let jobs = timeout(
        QUEUE_GIT_TIMEOUT,
        validate_merge_queue_workflow(git, base, &setting.workflow, from_fork),
    )
    .await
    .context("merge queue workflow validation timed out")
    .map_err(unavailable)?
    .map_err(unavailable)?
    .ok_or_else(|| {
        api_error(
            failure,
            "invalid or unsupported target merge queue workflow",
        )
    })?;
    for (required, message) in [
        (
            &setting.dependency_scan_job,
            "required dependency scan job was not found in the target workflow",
        ),
        (
            &setting.sast_scan_job,
            "required SAST scan job was not found in the target workflow",
        ),
    ] {
        if !required.is_empty() && !jobs.contains(required) {
            return Err(api_error(failure, message));
        }
    }
    Ok(())
}

async fn codeowner_requirements(
    git: &ReadRepository,
    base: &str,
    head: &str,
    actor: &Identity,
    drivers: &MergeDriverPolicy,
) -> std::result::Result<CodeownerRequirements, Response> {
    let (ancestor, _) = git_output(git, &["merge-base", "--is-ancestor", base, head], 0)
        .await
        .map_err(unavailable_for_merge)?;
    match ancestor.code() {
        Some(0) => requirements_for_result(git, base, head).await,
        Some(1) => {
            let preview = git
                .prepare_merge_queue_candidate(QueueCandidateRequest {
                    before: base,
                    head,
                    author_name: &actor.username,
                    author_email: &actor.email,
                    message: "Merge queue preview",
                    at: jiff::Timestamp::now(),
                    drivers,
                })
                .await
                .map_err(publication_error)?;
            requirements_for_result(preview.repository(), base, preview.oid()).await
        }
        _ => Err(merge_blocked("could not preview the merge result")),
    }
}

struct QueueIdentity {
    actor: Identity,
    headers: HeaderMap,
    credential: write_auth::Credential,
    ip: String,
    user_agent: String,
}

impl QueueIdentity {
    fn from_request<'a>(
        state: &'a RepositoryState,
        request: &Request,
    ) -> impl Future<Output = Result<Self, Response>> + use<'a> {
        let headers = request.headers().clone();
        let ip = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(peer)| peer.ip().to_canonical().to_string())
            .unwrap_or_default();
        let user_agent = headers
            .get(axum::http::header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .chars()
            .filter(|ch| !ch.is_control())
            .take(1024)
            .collect();
        async move {
            let (actor, credential) = write_auth::identify(&state.store, &headers)
                .await?
                .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))?;
            write_auth::require_mutation(&state.store, &actor, credential, &headers).await?;
            Ok(Self {
                actor,
                headers,
                credential,
                ip,
                user_agent,
            })
        }
    }

    fn audit(&self) -> CiRequestContext<'_> {
        CiRequestContext {
            actor: &self.actor,
            ip: &self.ip,
            user_agent: &self.user_agent,
        }
    }

    fn account_credential(&self) -> Result<AccountCredential<'_>, Response> {
        match self.credential {
            write_auth::Credential::Pat => {
                write_auth::bearer_token(&self.headers).map(AccountCredential::PersonalToken)
            }
            write_auth::Credential::Session => {
                write_auth::session_token(&self.headers).map(AccountCredential::BrowserSession)
            }
        }
        .ok_or_else(|| queue_error(MergeQueueError::CredentialRevoked))
    }
}

async fn lock(
    state: &RepositoryState,
    repo_id: i64,
) -> Result<forged_git::MergeQueueGuard, Response> {
    forged_git::lock_repository_merge_queue(state.repositories(), repo_id, LOCK_TIMEOUT)
        .await
        .map_err(|_| {
            let mut response = api_error(
                StatusCode::CONFLICT,
                "merge queue is processing this repository; retry shortly",
            );
            response
                .headers_mut()
                .insert(RETRY_AFTER, axum::http::HeaderValue::from_static("1"));
            response
        })
}

pub(super) fn queue_error(error: MergeQueueError) -> Response {
    match error {
        MergeQueueError::PullRequest(error) => super::mutation_error(error),
        MergeQueueError::Repository(PipelineControlError::RepositoryNotFound) => {
            api_error(StatusCode::NOT_FOUND, "repo not found")
        }
        MergeQueueError::Repository(PipelineControlError::Forbidden) => {
            api_error(StatusCode::FORBIDDEN, "repository write access required")
        }
        MergeQueueError::Repository(PipelineControlError::Maintenance(message)) => {
            private_response(
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(serde_json::json!({"error": message})),
                )
                    .into_response(),
            )
        }
        MergeQueueError::Repository(PipelineControlError::RepositoryChanged)
        | MergeQueueError::QueueChanged => api_error(
            StatusCode::CONFLICT,
            "merge queue state changed; reload the pull request",
        ),
        MergeQueueError::NotReady => api_error(
            StatusCode::CONFLICT,
            "an open, ready pull request with a configured merge queue is required",
        ),
        MergeQueueError::AlreadyPublished => api_error(
            StatusCode::CONFLICT,
            "this merge has already been published",
        ),
        MergeQueueError::CredentialRevoked => api_error(
            StatusCode::UNAUTHORIZED,
            "authorization changed; retry the request",
        ),
        MergeQueueError::MergeBlocked(reason) => merge_blocked(&reason),
        MergeQueueError::Unavailable(error) => unavailable(error),
        other => {
            eprintln!("merge queue request unavailable: {other:?}");
            api_error(StatusCode::SERVICE_UNAVAILABLE, "merge queue unavailable")
        }
    }
}

fn unavailable(error: anyhow::Error) -> Response {
    eprintln!("merge queue unavailable: {error:#}");
    api_error(StatusCode::SERVICE_UNAVAILABLE, "merge queue unavailable")
}
