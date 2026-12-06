mod descriptor;

use anyhow::Context;
use axum::{
    Json, Router,
    extract::{Path, RawQuery, Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use forged_git::{PublicationError, ReadRepository, UnusableBranchFile};
use forged_store::{
    AccountCredential, BranchWriteError, BranchWritePolicy, CatalogDeployment, CiRequestContext,
    Identity, PipelineControlError, ReadableRepository, RunnerScope, SecretProtectionMode,
};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::json;

use super::{
    api::RepositoryDto,
    api_error,
    git_changes::{
        branch_write_error, check_storage, check_web_write_secrets, reconcile_candidate_storage,
        target_is_advertised_default,
    },
    private_response, read_json,
    repo_management::lock_write_policy,
    repository::RepositoryState,
    write_auth::{self, BrowserTransport},
};
use crate::git_access::LOCK_TIMEOUT;

const REPO_ROUTE: &str = "/api/repos/{owner}/{name}/catalog";
const PAGE_SIZE: usize = 20;
const TEMPLATE_REQUEST_BYTES: usize = 4096;
const ADMIN_REQUIRED: &str = "repository administrator required";
const BOOTSTRAP_ACCESS_REQUIRED: &str =
    "an active repository and administrator access are required";

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let router = Router::new().route("/api/catalog", get(list));
    if writes {
        router
            .route(
                REPO_ROUTE,
                get(detail).put(registration).delete(registration),
            )
            .route(
                "/api/repos/{owner}/{name}/catalog/bootstrap",
                post(bootstrap),
            )
    } else {
        router.route(REPO_ROUTE, get(detail))
    }
}

#[derive(Serialize)]
struct CatalogEntry {
    repository: RepositoryDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    component: Option<descriptor::Component>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    issue: Option<DescriptorIssue>,
}

#[derive(Clone, Copy)]
enum DescriptorIssue {
    Missing,
    Invalid(&'static str),
    Unavailable,
}

impl DescriptorIssue {
    fn response(self) -> Response {
        match self {
            Self::Missing => api_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "committed catalog-info.yaml is required on the default branch",
            ),
            Self::Invalid(message) => api_error(StatusCode::UNPROCESSABLE_ENTITY, message),
            Self::Unavailable => api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "could not read the catalog descriptor",
            ),
        }
    }
}

impl Serialize for DescriptorIssue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Self::Missing => "missing",
            Self::Invalid(_) => "invalid",
            Self::Unavailable => "unavailable",
        })
    }
}

#[derive(Serialize)]
struct CatalogPage {
    items: Vec<CatalogEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<i64>,
}

#[derive(Serialize)]
struct RepositoryCatalog {
    #[serde(flatten)]
    entry: CatalogEntry,
    registered: bool,
    can_manage: bool,
    can_bootstrap: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_pipeline: Option<CatalogPipeline>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_deployment: Option<CatalogDeployment>,
}

#[derive(Serialize)]
struct CatalogPipeline {
    id: i64,
    #[serde(rename = "ref")]
    reference: String,
    commit_sha: String,
    status: String,
}

async fn list(
    State(state): State<RepositoryState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = identify(&state, &headers).await?;
    let params: Vec<_> =
        url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes()).collect();
    let find = |key| {
        params
            .iter()
            .find(|(name, _)| name == key)
            .map_or("", |(_, value)| value.as_ref())
    };
    let after = match find("after") {
        "" => 0,
        cursor => cursor
            .parse::<i64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "invalid catalog cursor"))?,
    };
    let mut repos = state
        .store
        .service_catalog_repositories(
            actor.id,
            find("namespace").trim(),
            after,
            (PAGE_SIZE + 1) as i64,
        )
        .await
        .map_err(|error| internal("could not list catalog services", error))?;
    let next = if repos.len() > PAGE_SIZE {
        repos.truncate(PAGE_SIZE);
        repos.last().map(|repo| repo.id)
    } else {
        None
    };
    let mut items = Vec::with_capacity(repos.len());
    for repo in repos {
        match read_entry(&state, &repo, actor.id).await {
            Ok((entry, _)) => items.push(entry),
            Err(response) if response.status() == StatusCode::UNAUTHORIZED => return Err(response),
            Err(_) => {}
        }
    }
    Ok(private_response(
        Json(CatalogPage { items, next }).into_response(),
    ))
}

async fn detail(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = identify(&state, &headers).await?;
    let repo = state.lookup(&owner, &name, Some(actor.id), false).await?;
    let can_manage = can_manage(&state, &repo, &actor).await?;
    let registered = state
        .store
        .service_catalog_registered(repo.id, actor.id)
        .await
        .map_err(|error| internal("could not load catalog registration", error))?;
    let (entry, git) = read_entry(&state, &repo, actor.id).await?;
    let can_bootstrap = if can_manage
        && !repo.is_archived
        && entry.revision.is_none()
        && matches!(entry.issue, Some(DescriptorIssue::Missing))
        && let Some(git) = git
    {
        git.has_no_branches().await.unwrap_or(false)
    } else {
        false
    };
    let mut result = RepositoryCatalog {
        entry,
        registered,
        can_manage,
        can_bootstrap,
        latest_pipeline: None,
        latest_deployment: None,
    };
    if registered {
        result.latest_pipeline = state
            .store
            .repository_pipelines(repo.id, actor.id, 1)
            .await
            .map_err(|error| internal("could not load catalog pipelines", error))?
            .into_iter()
            .next()
            .map(|pipeline| CatalogPipeline {
                id: pipeline.id,
                reference: pipeline.reference,
                commit_sha: pipeline.commit_sha,
                status: pipeline.status,
            });
        result.latest_deployment = state
            .store
            .service_catalog_deployment(repo.id, actor.id)
            .await
            .map_err(|error| internal("could not load catalog deployments", error))?;
    }
    Ok(private_response(Json(result).into_response()))
}

async fn registration(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repo, actor, credential) =
        write_auth::authorize_repository_read_mutation(&state, request.headers(), &owner, &name)
            .await?;
    if !can_manage(&state, &repo, &actor).await? {
        return Err(api_error(StatusCode::FORBIDDEN, ADMIN_REQUIRED));
    }
    let metadata = AuditMetadata::from_request(&request);
    let audit = metadata.for_actor(&actor);
    let _queue = lock_write_policy(&state, repo.id).await?;
    if request.method() == Method::DELETE {
        state
            .store
            .set_service_catalog_registration(&repo, &audit, credential, None)
            .await
            .map_err(|error| registration_error(error, "could not remove catalog registration"))?;
        return Ok(private_response(StatusCode::NO_CONTENT.into_response()));
    }

    let (entry, git) = read_entry(&state, &repo, actor.id).await?;
    if let Some(issue) = entry.issue {
        return Err(issue.response());
    }
    let revision = entry
        .revision
        .as_deref()
        .ok_or_else(|| DescriptorIssue::Unavailable.response())?;
    let git = git.ok_or_else(|| DescriptorIssue::Unavailable.response())?;
    let head = default_branch_revision(&git, &repo.default_branch)
        .await
        .map_err(DescriptorIssue::response)?;
    if head.as_deref() != Some(revision) {
        return Err(api_error(
            StatusCode::CONFLICT,
            "the default branch changed; reload and retry",
        ));
    }
    state
        .store
        .set_service_catalog_registration(&repo, &audit, credential, Some(revision))
        .await
        .map_err(|error| registration_error(error, "could not register catalog component"))?;
    Ok(private_response(
        Json(RepositoryCatalog {
            entry,
            registered: true,
            can_manage: true,
            can_bootstrap: false,
            latest_pipeline: None,
            latest_deployment: None,
        })
        .into_response(),
    ))
}

#[derive(Deserialize)]
struct TemplateRequest {
    owner: Option<String>,
}

async fn bootstrap(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, method) = identify(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, &headers).await?;
    let repo = state.lookup(&owner, &name, Some(actor.id), false).await?;
    if repo.is_archived || !can_manage(&state, &repo, &actor).await? {
        return Err(api_error(StatusCode::FORBIDDEN, BOOTSTRAP_ACCESS_REQUIRED));
    }
    let writes = state.uploads.clone().ok_or_else(|| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "repository writes unavailable",
        )
    })?;
    writes
        .spawn(async move {
            let credential = method
                .account(&headers)
                .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "authorization changed"))?;
            apply_template(&state, repo, &actor, credential, request).await
        })
        .await
        .map_err(|error| internal("could not commit the service template", error.into()))?
}

async fn apply_template(
    state: &RepositoryState,
    repo: ReadableRepository,
    actor: &Identity,
    credential: AccountCredential<'_>,
    request: Request,
) -> Result<Response, Response> {
    let _queue = lock_write_policy(state, repo.id).await?;
    let (repo, git) = state.open_authorized(repo, Some(actor.id), false).await?;
    if repo.is_archived || !can_manage(state, &repo, actor).await? {
        return Err(api_error(StatusCode::FORBIDDEN, BOOTSTRAP_ACCESS_REQUIRED));
    }
    if !git
        .has_no_branches()
        .await
        .map_err(|error| internal("could not check the repository", error))?
    {
        return Err(api_error(
            StatusCode::CONFLICT,
            "service template requires an empty repository",
        ));
    }
    let branch = repo.default_branch.as_str();
    let approval_root = state
        .store
        .push_approval_root(repo.id)
        .await
        .map_err(|error| unavailable("could not check organization approval policy", error))?;
    let _approval = if let Some(root) = approval_root {
        Some(
            forged_git::lock_repository_approval_policy(state.repositories(), root, LOCK_TIMEOUT)
                .await
                .map_err(|error| {
                    unavailable("could not lock organization approval policy", error)
                })?,
        )
    } else {
        None
    };
    let advertised_default = target_is_advertised_default(&git, branch)
        .await
        .map_err(|error| internal("could not check the repository", error))?;
    state
        .store
        .preflight_catalog_bootstrap(&repo, actor, advertised_default, approval_root)
        .await
        .map_err(bootstrap_error)?;
    let metadata = AuditMetadata::from_request(&request);
    let input = read_json::<Option<TemplateRequest>>(request, TEMPLATE_REQUEST_BYTES)
        .await
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid service template request"))?;
    let owner = input.and_then(|input| input.owner).unwrap_or_default();
    let template = descriptor::Template::new(&repo.name, repo.id, owner.trim())
        .map_err(|message| api_error(StatusCode::UNPROCESSABLE_ENTITY, message))?;
    let secret_mode = state
        .store
        .repo_secret_protection(repo.id)
        .await
        .map_err(|error| unavailable("could not check secret protection", error))?;
    if secret_mode == SecretProtectionMode::Block {
        let scan = forged_git::scan_file_content(&owner);
        check_web_write_secrets(state, repo.id, &actor.username, secret_mode, scan).await?;
    }
    let mut candidate = git
        .prepare_initial_commit(
            &template.files(),
            &actor.username,
            &actor.email,
            "Initialize service template",
        )
        .await
        .map_err(|error| internal("could not commit the service template", error))?;
    let revision = candidate.oid().to_owned();
    if secret_mode != SecretProtectionMode::Disabled {
        let scan = forged_git::scan_push_secrets(
            state.repositories(),
            git.as_ref(),
            Some(candidate.quarantine()),
            std::slice::from_ref(&revision),
        )
        .await;
        check_web_write_secrets(state, repo.id, &actor.username, secret_mode, scan).await?;
    }

    let storage = check_storage(state, repo.id, git.as_ref()).await?;
    let outcome = async {
        let commit_error = |error| internal("could not commit the service template", error);
        let executable = std::env::current_exe()
            .context("find the Git journal hook")
            .map_err(commit_error)?;
        let reservation = state
            .store
            .reserve_catalog_bootstrap(
                &repo,
                actor,
                credential,
                BranchWritePolicy {
                    branch,
                    advertised_default,
                    approval_root,
                    secret_mode,
                    storage,
                },
            )
            .await
            .map_err(bootstrap_error)?;
        candidate.promote().await.map_err(commit_error)?;
        git.publish_initial_branch(
            &executable,
            &actor.username,
            branch,
            &revision,
            advertised_default,
        )
        .await
        .map_err(|error| match error.downcast_ref::<PublicationError>() {
            Some(PublicationError::RefChanged) => api_error(
                StatusCode::CONFLICT,
                "the default branch was initialized by another request",
            ),
            _ => commit_error(error),
        })?;
        if let Err(error) = reservation
            .finish(&repo, &metadata.for_actor(actor), &revision)
            .await
        {
            eprintln!("could not record service template audit for {revision}: {error:#}");
        }
        Ok(private_response(
            (StatusCode::CREATED, Json(json!({ "revision": revision }))).into_response(),
        ))
    }
    .await;
    drop(candidate);
    reconcile_candidate_storage(state, repo.id, git.as_ref(), storage).await;
    outcome
}

async fn identify(
    state: &RepositoryState,
    headers: &HeaderMap,
) -> Result<(Identity, write_auth::Credential), Response> {
    write_auth::identify(&state.store, headers)
        .await?
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))
}

async fn can_manage(
    state: &RepositoryState,
    repo: &ReadableRepository,
    actor: &Identity,
) -> Result<bool, Response> {
    let scope = RunnerScope {
        repo_id: Some(repo.id),
        org_id: None,
    };
    let access = state
        .store
        .runner_scope_access(actor.id, &scope)
        .await
        .map_err(|error| internal("could not load catalog permissions", error))?;
    if !access.scope_exists || !access.is_active {
        return Err(api_error(StatusCode::NOT_FOUND, "repo not found"));
    }
    if !access.can_read {
        return Err(api_error(StatusCode::FORBIDDEN, "forbidden"));
    }
    Ok(access.can_admin)
}

async fn read_entry(
    state: &RepositoryState,
    repo: &ReadableRepository,
    actor_id: i64,
) -> Result<(CatalogEntry, Option<ReadRepository>), Response> {
    let mut entry = CatalogEntry {
        repository: RepositoryDto::summary(repo.clone()),
        component: None,
        revision: None,
        issue: None,
    };
    let (current, git) = match state
        .open_authorized(repo.clone(), Some(actor_id), false)
        .await
    {
        Ok(pair) => pair,
        Err(response) => {
            entry.issue = match response.status() {
                StatusCode::NOT_FOUND => Some(DescriptorIssue::Missing),
                StatusCode::CONFLICT | StatusCode::SERVICE_UNAVAILABLE => {
                    Some(DescriptorIssue::Unavailable)
                }
                _ => return Err(response),
            };
            return Ok((entry, None));
        }
    };
    let branch = current.default_branch.clone();
    entry.repository = RepositoryDto::summary(current);
    if let Err(issue) = read_descriptor(&git, &branch, &mut entry).await {
        entry.issue = Some(issue);
    }
    Ok((entry, Some(git)))
}

async fn read_descriptor(
    git: &ReadRepository,
    branch: &str,
    entry: &mut CatalogEntry,
) -> Result<(), DescriptorIssue> {
    use DescriptorIssue::{Invalid, Missing, Unavailable};
    let revision = default_branch_revision(git, branch).await?.ok_or(Missing)?;
    entry.revision = Some(revision.clone());
    let data = git
        .read_regular_file(&revision, descriptor::PATH, descriptor::MAX_BYTES)
        .await
        .map_err(|error| {
            if error.is::<UnusableBranchFile>() {
                Invalid("catalog-info.yaml must be a regular file of at most 32 KiB")
            } else {
                Unavailable
            }
        })?
        .ok_or(Missing)?;
    entry.component = Some(descriptor::parse(&data).map_err(Invalid)?);
    Ok(())
}

async fn default_branch_revision(
    git: &ReadRepository,
    branch: &str,
) -> Result<Option<String>, DescriptorIssue> {
    if !forged_git::valid_branch_name(branch) {
        return Err(DescriptorIssue::Unavailable);
    }
    let reference = format!("refs/heads/{branch}");
    tokio::time::timeout(LOCK_TIMEOUT, git.ref_object_id(&reference))
        .await
        .map_err(|_| DescriptorIssue::Unavailable)?
        .map_err(|_| DescriptorIssue::Unavailable)
}

fn registration_error(error: BranchWriteError, failure: &'static str) -> Response {
    match error {
        BranchWriteError::Repository(PipelineControlError::Forbidden) => {
            api_error(StatusCode::FORBIDDEN, ADMIN_REQUIRED)
        }
        BranchWriteError::Unavailable(error)
        | BranchWriteError::Repository(PipelineControlError::Unavailable(error)) => {
            internal(failure, error)
        }
        _ => branch_write_error(error),
    }
}

fn bootstrap_error(error: BranchWriteError) -> Response {
    match error {
        BranchWriteError::Repository(PipelineControlError::Forbidden) => {
            api_error(StatusCode::FORBIDDEN, BOOTSTRAP_ACCESS_REQUIRED)
        }
        _ => branch_write_error(error),
    }
}

fn internal(message: &'static str, error: anyhow::Error) -> Response {
    eprintln!("{message}: {error:#}");
    api_error(StatusCode::INTERNAL_SERVER_ERROR, message)
}

fn unavailable(message: &'static str, error: anyhow::Error) -> Response {
    eprintln!("{message}: {error:#}");
    api_error(StatusCode::SERVICE_UNAVAILABLE, message)
}

struct AuditMetadata {
    ip: String,
    user_agent: String,
}

impl AuditMetadata {
    fn from_request(request: &Request) -> Self {
        Self {
            ip: BrowserTransport::peer(request)
                .map(|ip| ip.to_string())
                .unwrap_or_default(),
            user_agent: request
                .headers()
                .get(header::USER_AGENT)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned(),
        }
    }

    fn for_actor<'a>(&'a self, actor: &'a Identity) -> CiRequestContext<'a> {
        CiRequestContext {
            actor,
            ip: &self.ip,
            user_agent: &self.user_agent,
        }
    }
}
