use anyhow::Context;
use axum::{
    Json,
    extract::Request,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_git::{
    MergeCandidateError, MergeCandidateRequest, MergeCandidateStyle, PublicationError,
    PullRequestPublication, ReadRepository, fork_snapshot_branch, scan_commit_message,
    scan_push_secrets,
};
use forged_store::{
    AccountCredential, ArmedPullRequest, CiRequestContext, DirectMergePolicy, Identity,
    PullRequest, QueueMergeCandidate, ReadableRepository, RecordedMergeEffect,
    SecretProtectionMode,
};

use crate::git_access::LOCK_TIMEOUT;

use super::super::{
    api_error,
    git_changes::{check_storage, reconcile_candidate_storage, require_clean_scan},
    private_response,
    write_auth::BrowserTransport,
};
use super::{
    RepositoryState, Summary,
    codeowners::requirements_for_result,
    lifecycle::{Mutation, lock_queue, resolve},
    load_from,
    queue::{queue_error, source_fork, target_is_advertised_default, verify_fork_head},
    unavailable,
};

pub(super) struct Audit {
    ip: String,
    agent: String,
}

impl Audit {
    pub(super) fn from_request(request: &Request) -> Self {
        Self {
            ip: BrowserTransport::peer(request)
                .map(|ip| ip.to_string())
                .unwrap_or_default(),
            agent: request
                .headers()
                .get(header::USER_AGENT)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .chars()
                .filter(|ch| !ch.is_control())
                .take(1024)
                .collect(),
        }
    }

    pub(super) fn context<'a>(&'a self, actor: &'a Identity) -> CiRequestContext<'a> {
        CiRequestContext {
            actor,
            user_agent: &self.agent,
            ip: &self.ip,
        }
    }
}

pub(super) struct MergeInput<'a> {
    pub(super) style: &'a str,
    pub(super) title: &'a str,
    pub(super) body: &'a str,
}

enum Authorization<'a> {
    Manual {
        credential: AccountCredential<'a>,
        audit: Audit,
    },
    Armed(&'a ArmedPullRequest),
}

pub(super) async fn run_manual(
    state: &RepositoryState,
    mutation: Mutation<'_>,
    number: i64,
    input: MergeInput<'_>,
    audit: Audit,
) -> Result<Response, Response> {
    run(
        state,
        mutation.repository,
        mutation.actor,
        number,
        input,
        Authorization::Manual {
            credential: mutation.credential,
            audit,
        },
    )
    .await
}

pub(super) async fn run_armed(
    state: &RepositoryState,
    repo: ReadableRepository,
    actor: Identity,
    arm: &ArmedPullRequest,
) -> Result<Response, Response> {
    let input = MergeInput {
        style: arm.style(),
        title: arm.title(),
        body: arm.body(),
    };
    run(
        state,
        repo,
        actor,
        arm.pr_number(),
        input,
        Authorization::Armed(arm),
    )
    .await
}

pub(super) async fn source_head(
    git: &ReadRepository,
    pull: &PullRequest,
) -> Result<String, Response> {
    if pull.source_repo_id.is_none() && pull.source_branch.starts_with("refs/forks/") {
        return Err(api_error(
            StatusCode::CONFLICT,
            "the source repository for the fork snapshot is unavailable",
        ));
    }
    if pull.source_branch == pull.target_branch {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "source and target must differ",
        ));
    }
    let Some(source_id) = pull.source_repo_id else {
        return resolve(git, &pull.source_branch).await;
    };
    if source_id == pull.repo_id || fork_snapshot_branch(&pull.source_branch, source_id).is_none() {
        return Err(api_error(
            StatusCode::CONFLICT,
            "fork source snapshot is unavailable",
        ));
    }
    git.resolve_pull_request_head(&pull.source_branch, pull.source_repo_id)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::CONFLICT, "fork source snapshot is unavailable"))
}

async fn run(
    state: &RepositoryState,
    repository: ReadableRepository,
    actor: Identity,
    number: i64,
    input: MergeInput<'_>,
    authorization: Authorization<'_>,
) -> Result<Response, Response> {
    let style = match input.style {
        "" | "ff" => None,
        "squash" => Some(MergeCandidateStyle::Squash),
        "rebase" => Some(MergeCandidateStyle::Rebase),
        _ => return Err(api_error(StatusCode::BAD_REQUEST, "unknown merge style")),
    };
    if input.title.contains('\0') || input.body.contains('\0') {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid merge message"));
    }
    let _queue = lock_queue(state, repository.id).await?;
    let (repo, git) = state
        .open_authorized(repository, Some(actor.id), false)
        .await?;
    if !repo.can_write {
        return Err(api_error(StatusCode::FORBIDDEN, "write access required"));
    }
    let pull = load_from(state, repo.id, number).await?;
    if pull.state != "open" || pull.is_draft {
        return Err(api_error(
            StatusCode::CONFLICT,
            "pull request is closed or a draft",
        ));
    }
    let head = source_head(&git, &pull).await?;
    let fork = source_fork(state, &repo, &pull).await?;
    if let Authorization::Armed(arm) = &authorization {
        let observed_head = fork
            .as_ref()
            .map(|source| source.head.as_str())
            .filter(|observed| *observed != arm.head_sha())
            .unwrap_or(&head);
        if arm.head_sha() != observed_head {
            state
                .store
                .dismiss_advanced_auto_merge(&repo, arm, observed_head)
                .await
                .map_err(queue_error)?;
            return Ok(private_response(StatusCode::NO_CONTENT.into_response()));
        }
        if !state
            .store
            .armed_pull_request_pipeline_ready(arm)
            .await
            .map_err(unavailable)?
        {
            return Ok(private_response(StatusCode::NO_CONTENT.into_response()));
        }
    }
    verify_fork_head(fork.as_ref(), &head)?;
    let setting = state
        .store
        .merge_queue_setting(repo.id, &pull.target_branch)
        .await
        .map_err(unavailable)?;
    if !setting.workflow.is_empty() {
        return Err(api_error(
            StatusCode::CONFLICT,
            "target branch requires the merge queue",
        ));
    }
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
    let base = resolve(&git, &pull.target_branch).await?;
    let advertised_default = target_is_advertised_default(&git, &pull.target_branch)
        .await
        .map_err(unavailable)?;
    let secret_mode = state
        .store
        .repo_secret_protection(repo.id)
        .await
        .map_err(unavailable)?;
    let mut candidate = if let Some(style) = style {
        let receive = state.receive.as_ref().ok_or_else(|| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Git merge service is unavailable",
            )
        })?;
        let title = input.title.trim();
        let title = if title.is_empty() { &pull.title } else { title };
        let body = input.body.trim();
        let message = if body.is_empty() {
            format!(
                "{title}\n\nMerges PR #{} from {} into {}",
                pull.number, pull.source_branch, pull.target_branch
            )
        } else {
            format!("{title}\n\n{body}")
        };
        if matches!(style, MergeCandidateStyle::Squash)
            && secret_mode == SecretProtectionMode::Block
        {
            require_clean_scan(
                state,
                repo.id,
                &actor.username,
                secret_mode,
                scan_commit_message(&message),
            )
            .await?;
        }
        Some(
            git.prepare_pull_request_merge(MergeCandidateRequest {
                style,
                before: &base,
                head: &head,
                message: &message,
                author_name: &actor.username,
                author_email: &actor.email,
                drivers: receive.merge_drivers(),
            })
            .await
            .map_err(publication_error)?,
        )
    } else {
        None
    };
    let result = candidate
        .as_ref()
        .map_or(head.as_str(), |candidate| candidate.oid())
        .to_owned();
    let merge_repository = candidate
        .as_ref()
        .map_or(&git, |candidate| candidate.repository());
    let protection = state
        .store
        .merge_review_protection(repo.id, &pull.target_branch)
        .await
        .map_err(unavailable)?;
    let codeowners = if protection.require_codeowner_review {
        Some(requirements_for_result(merge_repository, &base, &result).await?)
    } else {
        None
    };
    if secret_mode != SecretProtectionMode::Disabled {
        let quarantine = candidate.as_ref().map(|candidate| candidate.quarantine());
        let scan = scan_push_secrets(
            state.repositories(),
            git.as_ref(),
            quarantine,
            std::slice::from_ref(&result),
        )
        .await;
        require_clean_scan(state, repo.id, &actor.username, secret_mode, scan).await?;
    }
    let storage = check_storage(state, repo.id, git.as_ref()).await?;
    let outcome = async {
        let review = QueueMergeCandidate {
            request: &pull,
            head: &head,
            advertised_default,
            approval_root,
            codeowners: codeowners.as_ref(),
            workflow: "",
        };
        let auto = matches!(authorization, Authorization::Armed(_));
        let policy = DirectMergePolicy {
            source: fork.as_ref().map(|source| &source.catalog),
            secret_mode,
            storage,
        };
        let reservation = match authorization {
            Authorization::Manual { credential, audit } => {
                let request = audit.context(&actor);
                state
                    .store
                    .reserve_direct_pull_request_merge(&repo, credential, &request, review, policy)
                    .await
            }
            Authorization::Armed(arm) => {
                state
                    .store
                    .reserve_armed_pull_request_merge(&repo, arm, &actor, review, policy)
                    .await
            }
        }
        .map_err(queue_error)?;
        let executable = std::env::current_exe()
            .context("find the Git journal hook")
            .map_err(unavailable)?;
        let payload = serde_json::value::to_raw_value(&Summary::from(&pull))
            .context("encode recorded merge")
            .map_err(unavailable)?;
        if let Some(candidate) = &mut candidate {
            candidate.promote().await.map_err(unavailable)?;
        }
        let publication = PullRequestPublication {
            pr_id: pull.id,
            pusher: &actor.username,
            target: &pull.target_branch,
            source: &pull.source_branch,
            before: &base,
            head: &head,
            result: &result,
            auto,
            payload,
        };
        let event = match &fork {
            Some(source) => {
                git.publish_fork_pull_request_merge(&executable, publication, &source.git)
                    .await
            }
            None => {
                git.publish_pull_request_merge(&executable, publication)
                    .await
            }
        }
        .map_err(publication_error)?;
        reservation.finish().await.map_err(metadata_pending)?;
        let catalog = state
            .store
            .repository(repo.id)
            .await
            .map_err(metadata_pending)?;
        let merge = event
            .merge
            .context("missing recorded merge")
            .map_err(metadata_pending)?;
        state
            .store
            .persist_recorded_merge_effects(
                &catalog,
                RecordedMergeEffect {
                    event_id: &event.id,
                    pr_id: merge.pr_id,
                    commit: &result,
                    at: event.at,
                    auto: merge.auto,
                    pusher: &event.pusher,
                    queue_entry: merge.queue_entry,
                    payload: &merge.payload,
                },
            )
            .await
            .map_err(metadata_pending)?;
        let updated = load_from(state, repo.id, number).await?;
        Ok(private_response(
            Json(Summary::from(&updated)).into_response(),
        ))
    }
    .await;
    let staged_objects = candidate.is_some();
    drop(candidate);
    if staged_objects {
        reconcile_candidate_storage(state, repo.id, git.as_ref(), storage).await;
    }
    outcome
}

pub(super) fn publication_error(error: anyhow::Error) -> Response {
    if let Some(candidate) = error.downcast_ref::<MergeCandidateError>() {
        let (status, message) = match candidate {
            MergeCandidateError::Busy => {
                (StatusCode::SERVICE_UNAVAILABLE, "merge capacity is in use")
            }
            MergeCandidateError::Conflict => (
                StatusCode::CONFLICT,
                "merge conflicts; reconcile the branches and retry",
            ),
            MergeCandidateError::NoChanges => {
                (StatusCode::CONFLICT, "the merge would have no changes")
            }
            MergeCandidateError::Limit => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "merge candidate exceeds the processing limit",
            ),
            MergeCandidateError::CustomDriver => (
                StatusCode::CONFLICT,
                "repository has an unapproved Git merge driver or a checkout filter",
            ),
        };
        return api_error(status, message);
    }
    match error.downcast_ref::<PublicationError>() {
        Some(PublicationError::NotFastForward) => api_error(
            StatusCode::CONFLICT,
            "non-fast-forward; choose squash or rebase",
        ),
        Some(PublicationError::RefChanged | PublicationError::CandidateChanged) => {
            api_error(StatusCode::CONFLICT, "branch changed; reload and retry")
        }
        Some(PublicationError::OutcomeUnknown { .. }) => metadata_pending(error),
        None => unavailable(error),
    }
}

fn metadata_pending(error: anyhow::Error) -> Response {
    eprintln!("pull request journal reconciliation: {error:#}");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "merge outcome is pending journal recovery",
    )
}
