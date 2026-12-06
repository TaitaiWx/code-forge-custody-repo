use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::put,
};
use forged_store::{ArmedPullRequest, AutoMergeArmOutcome, AutoMergeSettings, Store};
use serde::{Deserialize, Serialize};
use tokio::time::{MissedTickBehavior, interval};
use tokio_util::sync::CancellationToken;

use crate::{Config, git_receive::ReceiveSettings};

use super::super::{api_error, private_response, read_json};
use super::{
    RepositoryState,
    lifecycle::{Mutation, lock_queue},
    load_from, merge,
    queue::{queue_error, verify_source_fork},
};

const SCAN_INTERVAL: Duration = Duration::from_secs(5);
const BATCH_SIZE: i64 = 24;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/pulls/{number}/auto-merge",
            put(enable).delete(disable),
        )
        .route(
            "/api/repos/{owner}/{name}/prs/{number}/auto-merge",
            put(enable).delete(disable),
        )
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ArmRequest {
    style: Option<String>,
    title: Option<String>,
    body: Option<String>,
    head_sha: Option<String>,
    confirm: bool,
}

#[derive(Serialize)]
struct ArmResponse<'a> {
    armed: bool,
    style: &'a str,
    armed_by: &'a str,
    head_sha: &'a str,
}

async fn enable(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let mutation = Mutation::authorize(&state, &headers, &owner, &name).await?;
    let input = read_json::<ArmRequest>(request, 128 * 1024).await?;
    if input
        .style
        .as_deref()
        .is_some_and(|style| !matches!(style, "" | "ff" | "squash" | "rebase"))
    {
        return Err(api_error(StatusCode::BAD_REQUEST, "unknown merge style"));
    }
    if [input.title.as_deref(), input.body.as_deref()]
        .into_iter()
        .flatten()
        .any(|text| text.contains('\0'))
    {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid merge message"));
    }

    let _queue = lock_queue(&state, mutation.repository.id).await?;
    let (repo, git) = state
        .open_authorized(mutation.repository, Some(mutation.actor.id), false)
        .await?;
    if !repo.can_write {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "write access required to arm auto-merge",
        ));
    }
    let pull = load_from(&state, repo.id, number).await?;
    if pull.state != "open" || pull.is_draft {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "auto-merge requires an open pull request that is ready for review",
        ));
    }
    let head = merge::source_head(&git, &pull).await?;
    let fork = verify_source_fork(&state, &repo, &pull, &head).await?;
    let result = state
        .store
        .arm_pull_request_auto_merge(
            &repo,
            &pull,
            &mutation.actor,
            mutation.credential,
            AutoMergeSettings {
                style: input.style.as_deref(),
                title: input.title.as_deref().map(str::trim),
                body: input.body.as_deref().map(str::trim),
                head_sha: &head,
                expected_head: input.head_sha.as_deref(),
                confirm: input.confirm,
                source: fork.as_ref().map(|source| &source.catalog),
            },
        )
        .await
        .map_err(queue_error)?;
    match result {
        AutoMergeArmOutcome::Armed { style } => Ok(private_response(
            Json(ArmResponse {
                armed: true,
                style: &style,
                armed_by: &mutation.actor.username,
                head_sha: &head,
            })
            .into_response(),
        )),
        AutoMergeArmOutcome::ConfirmationRequired => Err(api_error(
            StatusCode::CONFLICT,
            "confirm the auto-merge request with the current head_sha",
        )),
        AutoMergeArmOutcome::HeadChanged => Err(api_error(
            StatusCode::CONFLICT,
            "the source commit changed; reload the pull request and confirm again",
        )),
        AutoMergeArmOutcome::RequestChanged => Err(api_error(
            StatusCode::CONFLICT,
            "the auto-merge request changed; reload the pull request",
        )),
    }
}

async fn disable(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let mutation = Mutation::authorize(&state, &headers, &owner, &name).await?;
    let _queue = lock_queue(&state, mutation.repository.id).await?;
    state
        .store
        .disarm_pull_request_auto_merge(
            &mutation.repository,
            number,
            &mutation.actor,
            mutation.credential,
        )
        .await
        .map_err(queue_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

pub(crate) fn run(
    store: Store,
    config: &Config,
    receive: Arc<ReceiveSettings>,
    shutdown: CancellationToken,
) -> impl Future<Output = ()> + Send + 'static {
    let state = RepositoryState::new(
        store,
        config,
        None,
        None,
        Some(receive),
        crate::mail_tasks::MailDelivery::configure(config, false),
    );
    reconcile(state, shutdown)
}

async fn reconcile(state: RepositoryState, shutdown: CancellationToken) {
    let mut ticks = interval(SCAN_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut cursor = 0;
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            _ = ticks.tick() => {}
        }
        let arms = match state
            .store
            .armed_pull_requests_after(cursor, BATCH_SIZE)
            .await
        {
            Ok(arms) => arms,
            Err(error) => {
                eprintln!("could not scan pull request auto-merge arms: {error:#}");
                continue;
            }
        };
        let next = if arms.len() as i64 == BATCH_SIZE {
            arms.last().map_or(0, ArmedPullRequest::id)
        } else {
            0
        };
        for arm in arms {
            // Do not cancel a publication midway through its Git transaction.
            if shutdown.is_cancelled() {
                return;
            }
            if let Err(error) = attempt(&state, &arm).await {
                eprintln!(
                    "auto-merge of repository {} pull request #{}: {error:#}",
                    arm.repo_id(),
                    arm.pr_number()
                );
            }
        }
        cursor = next;
    }
}

async fn attempt(state: &RepositoryState, arm: &ArmedPullRequest) -> Result<()> {
    let Some(actor) = state.store.auto_merge_arming_actor(arm).await? else {
        return Ok(());
    };
    let Some(catalog) = state.store.repository_by_id(arm.repo_id()).await? else {
        return Ok(());
    };
    let Ok(repo) = state
        .lookup(&catalog.namespace, &catalog.name, Some(actor.id), false)
        .await
    else {
        return Ok(());
    };
    if repo.id != arm.repo_id() || !repo.can_write {
        return Ok(());
    }
    match merge::run_armed(state, repo, actor, arm).await {
        Ok(_) => Ok(()),
        Err(response) if response.status().is_server_error() => Err(anyhow::anyhow!(
            "merge unavailable (HTTP {})",
            response.status()
        ))
        .context("reconcile armed pull request"),
        Err(_) => Ok(()),
    }
}
