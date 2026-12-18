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
    PullRequest, QueueMergeCandidate, ReadableRepository, SecretProtectionMode,
};

use crate::git_access::LOCK_TIMEOUT;

use super::super::{
    api_error,
    git_changes::{check_storage_limit, reconcile_candidate_storage, require_clean_scan},
    private_response,
    write_auth::BrowserTransport,
};
use super::{
    RepositoryState, Summary,
    codeowners::requirements_for_result,
    lifecycle::{Mutation, lock_branches, lock_queue, resolve, resolve_pair},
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
    let start = std::time::Instant::now();
    let style = match input.style {
        "" | "ff" => None,
        "squash" => Some(MergeCandidateStyle::Squash),
        "rebase" => Some(MergeCandidateStyle::Rebase),
        _ => return Err(api_error(StatusCode::BAD_REQUEST, "unknown merge style")),
    };
    if input.title.contains('\0') || input.body.contains('\0') {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid merge message"));
    }
    let direct = style.is_none() && matches!(&authorization, Authorization::Manual { .. });
    let (_policy, _queue) = if direct {
        let guard = forged_git::lock_repository_receive_policy(
            state.repositories(),
            repository.id,
            LOCK_TIMEOUT,
        )
        .await
        .map_err(|_| api_error(StatusCode::CONFLICT, "repository review state is busy"))?;
        (Some(guard), None)
    } else {
        (None, Some(lock_queue(state, repository.id).await?))
    };
    let policy_ready = start.elapsed();
    let id = repository.id;
    let (opened, plan) = tokio::join!(
        state.open_authorized(repository, Some(actor.id), false),
        state.store.direct_merge_plan(id, number)
    );
    let (repo, git) = opened?;
    if !repo.can_write {
        return Err(api_error(StatusCode::FORBIDDEN, "write access required"));
    }
    let plan = plan
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "PR not found"))?;
    let pull = plan.request;
    if pull.state != "open" || pull.is_draft {
        return Err(api_error(
            StatusCode::CONFLICT,
            "pull request is closed or a draft",
        ));
    }
    let loaded = start.elapsed();
    let (head, base) = if matches!(&authorization, Authorization::Manual { .. })
        && pull.source_repo_id.is_none()
        && !pull.source_branch.starts_with("refs/forks/")
        && pull.source_branch != pull.target_branch
    {
        let [head, base] = resolve_pair(&git, &pull.source_branch, &pull.target_branch).await?;
        (head, Some(base))
    } else {
        (source_head(&git, &pull).await?, None)
    };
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
    let approval_root = plan.approval_root;
    if plan.queued {
        return Err(api_error(
            StatusCode::CONFLICT,
            "target branch requires the merge queue",
        ));
    }
    let _approval = if let Some(root) = approval_root {
        Some(
            forged_git::lock_repository_approval_policy(state.repositories(), root, LOCK_TIMEOUT)
                .await
                .map_err(unavailable)?,
        )
    } else {
        None
    };
    let base = match base {
        Some(base) => base,
        None => resolve(&git, &pull.target_branch).await?,
    };
    let advertised_default = approval_root.is_some()
        && target_is_advertised_default(&git, &pull.target_branch)
            .await
            .map_err(unavailable)?;
    let secret_mode = plan.secret_mode;
    let reviewed = start.elapsed();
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
    let codeowners = if plan.require_codeowner_review {
        Some(requirements_for_result(merge_repository, &base, &result).await?)
    } else {
        None
    };

    let payload = serde_json::value::to_raw_value(&Summary::from(&pull))
        .context("encode recorded merge")
        .map_err(unavailable)?;
    let publication = PullRequestPublication {
        pr_id: pull.id,
        pusher: &actor.username,
        target: &pull.target_branch,
        source: &pull.source_branch,
        before: &base,
        head: &head,
        result: &result,
        auto: matches!(authorization, Authorization::Armed(_)),
        payload,
    };
    let ready = start.elapsed();
    let scan = async {
        if crate::lfs_policy::merge(&state.store, merge_repository, actor.id, &base, &result)
            .await
            .map_err(unavailable)?
        {
            return Err(api_error(StatusCode::CONFLICT, crate::lfs_policy::CONFLICT));
        }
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
        Ok::<_, Response>(start.elapsed())
    };
    let prepare = async {
        let prepared = git
            .prepare_publication(
                publication,
                fork.as_ref().map(|source| &source.git),
                candidate.as_ref(),
            )
            .await;
        (prepared, start.elapsed())
    };
    let (scanned, (prepared, prepared_at)) = tokio::join!(scan, prepare);
    let scanned = scanned?;
    let prepared = prepared.map_err(publication_error)?;
    let checked = start.elapsed();
    let storage = check_storage_limit(state, repo.id, git.as_ref(), plan.storage_limit).await?;
    let planned = start.elapsed();
    let outcome = async {
        let review = QueueMergeCandidate {
            request: &pull,
            head: &head,
            advertised_default,
            approval_root,
            codeowners: codeowners.as_ref(),
            workflow: "",
        };
        let policy = DirectMergePolicy {
            source: fork.as_ref().map(|source| &source.catalog),
            secret_mode,
            storage,
        };
        let turn = if direct {
            Some(
                lock_branches(
                    state,
                    repo.id,
                    &pull.source_branch,
                    &pull.target_branch,
                    tokio::time::Instant::now() + LOCK_TIMEOUT,
                )
                .await?,
            )
        } else {
            None
        };
        let writing = start.elapsed();
        let reserve = async {
            match authorization {
                Authorization::Manual { credential, audit } => {
                    let request = audit.context(&actor);
                    state
                        .store
                        .reserve_direct_pull_request_merge(
                            &repo, credential, &request, review, policy,
                        )
                        .await
                }
                Authorization::Armed(arm) => {
                    state
                        .store
                        .reserve_armed_pull_request_merge(&repo, arm, &actor, review, policy)
                        .await
                }
            }
            .map_err(queue_error)
        };
        let (reservation, publication, reserved) = if direct && fork.is_none() && base != result {
            let (authorization, publication) = tokio::join!(reserve, prepared.start());
            (
                authorization?,
                publication.map_err(publication_error)?,
                start.elapsed(),
            )
        } else {
            let reservation = reserve.await?;
            let reserved = start.elapsed();
            if let Some(candidate) = &mut candidate {
                candidate.promote().await.map_err(unavailable)?;
            }
            (
                reservation,
                prepared.start().await.map_err(publication_error)?,
                reserved,
            )
        };
        let event = publication.publish().await.map_err(publication_error)?;
        let published = start.elapsed();
        let merge = event
            .merge
            .context("missing recorded merge")
            .map_err(metadata_pending)?;
        let updated = reservation
            .finish_merge(repo.id, merge.pr_id, &event.id, &result, event.at)
            .await
            .map_err(metadata_pending)?;
        drop(turn);
        let mut timings = super::lifecycle::server_timing([
            ("merge_policy", policy_ready),
            ("merge_load", loaded),
            ("merge_review", reviewed),
            ("merge_candidate", ready),
            ("merge_checks", checked),
            ("merge_storage", planned),
            ("merge_writer", writing),
            ("merge_reserve", reserved),
            ("merge_publish", published),
            ("merge_finish", start.elapsed()),
        ]);
        use std::fmt::Write;
        let _ = write!(
            timings,
            ", merge_plan;dur={:.2}, merge_scan;dur={:.2}, merge_prepare;dur={:.2}",
            (planned - policy_ready).as_secs_f64() * 1000.,
            (scanned - ready).as_secs_f64() * 1000.,
            (prepared_at - ready).as_secs_f64() * 1000.
        );
        Ok(private_response(
            ([("server-timing", timings)], Json(Summary::from(&updated))).into_response(),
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
