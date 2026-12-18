use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use forged_git::ReadRepository;
use forged_store::{NewPullRequest, PendingPushWorkflow, PullRequestChange, PullRequestWorkflows};
use serde::Deserialize;

use crate::{git_access::LOCK_TIMEOUT, push_ci::plan_pull_request_lifecycle};

use super::super::{api_error, private_response, read_json, write_auth};
use super::{
    RepositoryState, Summary, codeowners::automatic_reviewers, load_from, merge, mutation_error,
    unavailable,
};

const MAX_BODY: usize = 256 * 1024;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/repos/{owner}/{name}/prs", post(create))
        .route("/api/repos/{owner}/{name}/pulls", post(create))
        .route(
            "/api/repos/{owner}/{name}/prs/{number}/comments",
            post(comment),
        )
        .route(
            "/api/repos/{owner}/{name}/pulls/{number}/comments",
            post(comment),
        )
        .route(
            "/api/repos/{owner}/{name}/prs/{number}/action",
            post(action),
        )
        .route(
            "/api/repos/{owner}/{name}/pulls/{number}/action",
            post(action),
        )
        .route("/api/repos/{owner}/{name}/prs/{number}/draft", post(draft))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CreateInput {
    title: String,
    description: String,
    body: String,
    source_branch: String,
    target_branch: String,
    head: String,
    base: String,
    draft: bool,
}

struct LifecyclePlan {
    head: String,
    workflows: Vec<PendingPushWorkflow>,
}

impl LifecyclePlan {
    fn dispatch(&self) -> PullRequestWorkflows<'_> {
        PullRequestWorkflows {
            head: &self.head,
            workflows: &self.workflows,
        }
    }
}

pub(super) use write_auth::RepositoryMutation as Mutation;

impl<'a> Mutation<'a> {
    pub(super) async fn authorize(
        state: &RepositoryState,
        headers: &'a HeaderMap,
        owner: &str,
        name: &str,
    ) -> Result<Self, Response> {
        Self::from_identity(state, headers, owner, name, None).await
    }

    async fn from_identity(
        state: &RepositoryState,
        headers: &'a HeaderMap,
        owner: &str,
        name: &str,
        viewer: Option<write_auth::RequestIdentity>,
    ) -> Result<Self, Response> {
        write_auth::RequestIdentity::resolve(viewer, state, headers)
            .await?
            .repository_mutation(state, headers, owner, name)
            .await
    }
}

pub(in crate::http) async fn create(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    mut request: Request,
) -> Result<Response, Response> {
    let start = std::time::Instant::now();
    let viewer = request
        .extensions_mut()
        .remove::<write_auth::RequestIdentity>();
    let headers = request.headers().clone();
    let mutation = Mutation::from_identity(&state, &headers, &owner, &name, viewer).await?;
    let authorized = start.elapsed();
    let input = read_json::<CreateInput>(request, MAX_BODY).await?;
    if input.title.trim().is_empty() || input.title.contains('\0') {
        return Err(api_error(StatusCode::BAD_REQUEST, "title required"));
    }
    let description = preferred(&input.description, &input.body);
    if description.contains('\0') {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid description"));
    }
    let busy = || {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "pull request queue is busy",
        )
    };
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    let auth = start.elapsed();
    let (repo, git) = state
        .open_authorized(mutation.repository, Some(mutation.actor.id), false)
        .await?;
    let opened = start.elapsed();
    if repo.is_archived {
        return Err(api_error(StatusCode::FORBIDDEN, "repository is archived"));
    }
    let source = short_branch(preferred(&input.source_branch, &input.head));
    let target = preferred(&input.target_branch, &input.base);
    let target = if target.is_empty() {
        &repo.default_branch
    } else {
        short_branch(target)
    };
    if source == target {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "source and target must differ",
        ));
    }
    if source.starts_with("refs/forks/") {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "use a fork pull request for a fork source",
        ));
    }
    let admit = async || {
        tokio::time::timeout_at(deadline, state.pr_plans.acquire())
            .await
            .map_err(|_| busy())?
            .map_err(|_| busy())
    };
    let planning = admit().await?;
    let admitted = start.elapsed();
    let tips = resolve_pair(&git, source, target).await?;
    let resolved = start.elapsed();
    let [source_tip, target_tip] = &tips;
    let reviewers = automatic_reviewers(&git, target_tip, source_tip);
    let (plan, codeowners) = if repo.can_write {
        let (plan, owners) = tokio::join!(
            plan_lifecycle(&git, source_tip.clone(), target_tip, target, "opened"),
            reviewers,
        );
        (Some(plan?), owners)
    } else {
        (None, reviewers.await)
    };
    let planned = start.elapsed();
    drop(planning);
    let turn = lock_branches(&state, repo.id, source, target, deadline).await?;
    let writing = start.elapsed();
    let counter =
        tokio::time::timeout_at(deadline, state.pr_allocations.join(repo.id).lock_owned())
            .await
            .map_err(|_| busy())?;
    let queued = start.elapsed();
    let slot = admit().await?;
    let launching = start.elapsed();
    let verification = git
        .begin_pull_request_verification(source, target, &tips)
        .await
        .map_err(unavailable)?;
    let started = start.elapsed();
    let creation = tokio::time::timeout_at(deadline, state.store.begin_pull_request_creation())
        .await
        .map_err(|_| busy())?
        .map_err(mutation_error)?;
    drop(slot);
    let acquired = start.elapsed();
    let allocation = creation
        .allocate(
            &repo,
            &mutation.actor,
            mutation.credential,
            NewPullRequest {
                title: &input.title,
                description,
                source_branch: source,
                target_branch: target,
                is_draft: input.draft,
            },
            plan.as_ref().map(LifecyclePlan::dispatch),
            &codeowners,
        )
        .await
        .map_err(mutation_error)?;
    let allocated = start.elapsed();
    drop(counter);
    let prepare = async {
        let pending = allocation.prepare().await.map_err(mutation_error)?;
        Ok((pending, start.elapsed()))
    };
    let validate = async {
        let pins = verification.pin().await.map_err(|error| {
            if matches!(
                error.downcast_ref(),
                Some(forged_git::PublicationError::RefChanged)
            ) {
                api_error(
                    StatusCode::CONFLICT,
                    "pull request branches changed or are busy",
                )
            } else {
                unavailable(error)
            }
        })?;
        Ok((pins, start.elapsed()))
    };
    let ((pending, prepared), (pins, pinned)) =
        tokio::time::timeout_at(deadline, async { tokio::try_join!(prepare, validate) })
            .await
            .map_err(|_| busy())??;
    let validated = start.elapsed();
    let created = pending.commit().await.map_err(mutation_error)?;
    let committed = start.elapsed();
    drop(pins);
    drop(turn);
    crate::http::ai::schedule_review(&state, &headers, &repo.namespace, &repo.name, &created);
    let phases = [
        ("auth", auth),
        ("open_repo", opened),
        ("admission", admitted),
        ("plan", planned),
        ("writer", writing),
        ("counter_queue", queued),
        ("verify_queue", launching),
        ("verify_start", started),
        ("db_begin", acquired),
        ("db_allocate", allocated),
        ("prepare", validated),
        ("db_commit", committed),
    ];
    let mut durations = server_timing(phases);
    use std::fmt::Write;
    for (name, elapsed) in [
        ("db", (prepared - started) + (committed - validated)),
        ("db_hold", committed - acquired),
        ("db_write", prepared - acquired),
        ("refs", pinned - allocated),
        ("access", authorized),
        ("access_pool", mutation.pool_wait),
        ("access_query", mutation.query),
        ("body", auth - authorized),
        ("tips", resolved - admitted),
        ("workflow", planned - resolved),
    ] {
        let _ = write!(
            durations,
            ", {name};dur={:.2}",
            elapsed.as_secs_f64() * 1000.
        );
    }
    Ok(private_response(
        (
            StatusCode::CREATED,
            [("server-timing", durations)],
            Json(Summary::from(&created)),
        )
            .into_response(),
    ))
}

#[derive(Deserialize)]
struct CommentInput {
    body: String,
}

pub(in crate::http) async fn comment(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    mut request: Request,
) -> Result<Response, Response> {
    let viewer = request
        .extensions_mut()
        .remove::<write_auth::RequestIdentity>();
    let headers = request.headers().clone();
    let mutation = Mutation::from_identity(&state, &headers, &owner, &name, viewer).await?;
    let input = read_json::<CommentInput>(request, MAX_BODY).await?;
    if input.body.trim().is_empty() || input.body.contains('\0') {
        return Err(api_error(StatusCode::BAD_REQUEST, "body required"));
    }
    let comment = state
        .store
        .add_pull_request_comment(
            &mutation.repository,
            number,
            &mutation.actor,
            mutation.credential,
            &input.body,
            &crate::http::discussion_mentions(&input.body),
        )
        .await
        .map_err(mutation_error)?;
    Ok(private_response(
        (StatusCode::CREATED, Json(comment)).into_response(),
    ))
}

#[derive(Deserialize)]
struct ActionInput {
    action: String,
    #[serde(default)]
    style: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: String,
}

async fn action(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    mut request: Request,
) -> Result<Response, Response> {
    let viewer = request
        .extensions_mut()
        .remove::<write_auth::RequestIdentity>();
    let headers = request.headers().clone();
    let audit = merge::Audit::from_request(&request);
    let input = read_json::<ActionInput>(request, MAX_BODY).await?;
    if input.action == "merge" {
        let tasks = state.uploads.clone().ok_or_else(|| {
            api_error(StatusCode::SERVICE_UNAVAILABLE, "merge service unavailable")
        })?;
        return tasks
            .spawn(async move {
                let mutation =
                    Mutation::from_identity(&state, &headers, &owner, &name, viewer).await?;
                merge::run_manual(
                    &state,
                    mutation,
                    number,
                    merge::MergeInput {
                        style: &input.style,
                        title: &input.title,
                        body: &input.body,
                    },
                    audit,
                )
                .await
            })
            .await
            .map_err(|error| unavailable(error.into()))?;
    }
    let mutation = Mutation::from_identity(&state, &headers, &owner, &name, viewer).await?;
    let change = match input.action.as_str() {
        "close" => PullRequestChange::Close,
        "reopen" => PullRequestChange::Reopen,
        _ => return Err(api_error(StatusCode::BAD_REQUEST, "unknown action")),
    };
    change_state(&state, mutation, number, change).await
}

#[derive(Deserialize)]
struct DraftInput {
    draft: bool,
}

async fn draft(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    mut request: Request,
) -> Result<Response, Response> {
    let viewer = request
        .extensions_mut()
        .remove::<write_auth::RequestIdentity>();
    let headers = request.headers().clone();
    let mutation = Mutation::from_identity(&state, &headers, &owner, &name, viewer).await?;
    let input = read_json::<DraftInput>(request, 8192).await?;
    change_state(
        &state,
        mutation,
        number,
        PullRequestChange::SetDraft(input.draft),
    )
    .await
}

async fn change_state(
    state: &RepositoryState,
    mutation: Mutation<'_>,
    number: i64,
    change: PullRequestChange,
) -> Result<Response, Response> {
    let _queue = lock_queue(state, mutation.repository.id).await?;
    let current = state
        .lookup(
            &mutation.repository.namespace,
            &mutation.repository.name,
            Some(mutation.actor.id),
            false,
        )
        .await?;
    if current.id != mutation.repository.id {
        return Err(api_error(
            StatusCode::CONFLICT,
            "repository changed; reload and retry",
        ));
    }
    let observed = load_from(state, current.id, number).await?;
    let schedule_reopen = matches!(change, PullRequestChange::Reopen)
        && observed.state == "closed"
        && current.can_write
        && observed.source_repo_id.is_none()
        && !observed.source_branch.starts_with("refs/forks/");
    let opened = if schedule_reopen {
        Some(
            state
                .open_authorized(current, Some(mutation.actor.id), false)
                .await?,
        )
    } else {
        None
    };
    let repo = match &opened {
        Some((canonical, _)) => canonical,
        None => &mutation.repository,
    };
    let plan = if let Some((repo, git)) = &opened {
        if !repo.can_write {
            return Err(api_error(
                StatusCode::CONFLICT,
                "repository permissions changed; retry",
            ));
        }
        let target = &observed.target_branch;
        let source_tip = resolve(git, &observed.source_branch).await?;
        let target_tip = resolve(git, target).await?;
        Some(plan_lifecycle(git, source_tip, &target_tip, target, "reopened").await?)
    } else {
        None
    };
    let updated = state
        .store
        .change_pull_request(
            repo,
            &observed,
            &mutation.actor,
            mutation.credential,
            change,
            plan.as_ref().map(LifecyclePlan::dispatch),
        )
        .await
        .map_err(mutation_error)?;
    Ok(private_response(
        Json(Summary::from(&updated)).into_response(),
    ))
}

fn preferred<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.is_empty() { fallback } else { value }
}

fn short_branch(value: &str) -> &str {
    value.strip_prefix("refs/heads/").unwrap_or(value)
}

pub(super) async fn resolve_pair(
    git: &ReadRepository,
    source: &str,
    target: &str,
) -> Result<[String; 2], Response> {
    git.branch_tips(source, target)
        .await
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid branch"))?
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "branch not found"))
}

pub(super) async fn resolve(git: &ReadRepository, branch: &str) -> Result<String, Response> {
    git.resolve_stored_branch_commit(branch)
        .await
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid branch"))?
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "branch not found"))
}

async fn plan_lifecycle(
    git: &ReadRepository,
    head: String,
    target_tip: &str,
    target: &str,
    action: &'static str,
) -> Result<LifecyclePlan, Response> {
    let workflows = plan_pull_request_lifecycle(git, &head, target, target_tip, action)
        .await
        .map_err(unavailable)?;
    Ok(LifecyclePlan { head, workflows })
}

pub(super) fn server_timing<const N: usize>(phases: [(&str, std::time::Duration); N]) -> String {
    let mut previous = std::time::Duration::ZERO;
    phases
        .map(|(key, at)| {
            let seconds = (at - previous).as_secs_f64();
            previous = at;
            format!("{key};dur={:.2}", seconds * 1000.)
        })
        .join(", ")
}

pub(super) async fn lock_branches(
    state: &RepositoryState,
    id: i64,
    source: &str,
    target: &str,
    deadline: tokio::time::Instant,
) -> Result<[tokio::sync::OwnedMutexGuard<()>; 2], Response> {
    if source == target {
        return Err(api_error(StatusCode::CONFLICT, "identical branches"));
    }
    let mut branches = [source, target];
    branches.sort_unstable();
    let [first, second] = branches.map(|branch| state.publications.join((id, branch.into())));
    tokio::time::timeout_at(deadline, async move {
        [first.lock_owned().await, second.lock_owned().await]
    })
    .await
    .map_err(|_| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "branch publication is busy",
        )
    })
}

pub(super) async fn lock_queue(
    state: &RepositoryState,
    id: i64,
) -> Result<forged_git::MergeQueueGuard, Response> {
    forged_git::lock_repository_merge_queue(state.repositories(), id, LOCK_TIMEOUT)
        .await
        .map_err(|_| api_error(StatusCode::CONFLICT, "repository review state is busy"))
}
