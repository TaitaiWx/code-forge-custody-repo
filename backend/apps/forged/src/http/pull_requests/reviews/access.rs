use std::fs::File;

use anyhow::{Context, Result};
use axum::{
    http::{HeaderMap, StatusCode},
    response::Response,
};
use forged_git::ReadRepository;
use forged_store::{
    AccountCredential, Identity, PullRequest, ReadableRepository, ReviewChange, ReviewChangeResult,
    ReviewHead,
};

use crate::{
    git_access::LOCK_TIMEOUT,
    http::{RepositoryState, api_error, write_auth},
};

use super::{PullPath, pr_not_found, review_error, unauthorized, unavailable};

pub(super) struct Mutation {
    pub(super) actor: Identity,
    credential: write_auth::Credential,
    repo: ReadableRepository,
    pr: PullRequest,
    git: ReadRepository,
    _queue: forged_git::MergeQueueGuard,
}

impl Mutation {
    pub(super) async fn begin(
        state: &RepositoryState,
        headers: &HeaderMap,
        (owner, name, number): &PullPath,
    ) -> Result<Self, Response> {
        let (actor, credential) = write_auth::identify(&state.store, headers)
            .await?
            .ok_or_else(unauthorized)?;
        write_auth::require_mutation(&state.store, &actor, credential, headers).await?;
        let repo = state.lookup(owner, name, Some(actor.id), false).await?;
        let queue =
            forged_git::lock_repository_merge_queue(state.repositories(), repo.id, LOCK_TIMEOUT)
                .await
                .map_err(|_| {
                    api_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "could not lock repository review state",
                    )
                })?;
        let (repo, git) = state.open_authorized(repo, Some(actor.id), false).await?;
        let pr = state
            .store
            .pull_request(repo.id, *number)
            .await
            .map_err(unavailable)?
            .ok_or_else(pr_not_found)?;
        Ok(Self {
            actor,
            credential,
            repo,
            pr,
            git,
            _queue: queue,
        })
    }

    pub(super) async fn execute(
        &self,
        state: &RepositoryState,
        headers: &HeaderMap,
        change: ReviewChange<'_>,
    ) -> Result<ReviewChangeResult, Response> {
        let credential = match self.credential {
            write_auth::Credential::Pat => {
                write_auth::bearer_token(headers).map(AccountCredential::PersonalToken)
            }
            write_auth::Credential::Session => {
                write_auth::session_token(headers).map(AccountCredential::BrowserSession)
            }
        }
        .ok_or_else(unauthorized)?;
        state
            .store
            .change_pull_request_review(&self.repo, &self.pr, &self.actor, credential, change)
            .await
            .map_err(review_error)
    }

    pub(super) async fn head(&self, state: &RepositoryState) -> Result<CapturedHead, Response> {
        let root = state
            .store
            .push_approval_root(self.repo.id)
            .await
            .map_err(unavailable)?;
        let approval = if let Some(root) = root {
            Some(
                forged_git::lock_repository_approval_policy(
                    state.repositories(),
                    root,
                    LOCK_TIMEOUT,
                )
                .await
                .map_err(|_| {
                    api_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "could not lock organization approval policy",
                    )
                })?,
            )
        } else {
            None
        };
        let current = self.source_head().await?;
        let targets_advertised_default = advertised_target(&self.git, &self.pr.target_branch)
            .await
            .map_err(unavailable)?;
        Ok(CapturedHead {
            current,
            targets_advertised_default,
            _approval: approval,
        })
    }

    pub(super) async fn source_head(&self) -> Result<Option<String>, Response> {
        self.git
            .resolve_pull_request_head(&self.pr.source_branch, self.pr.source_repo_id)
            .await
            .map_err(unavailable)
    }

    pub(super) async fn check_ai_review(
        &self,
        actor: i64,
        expected: &PullRequest,
        target_tip: &str,
        head: &str,
    ) -> Result<(), Response> {
        if self.actor.id != actor {
            return Err(unauthorized());
        }
        let changed = || {
            api_error(
                StatusCode::CONFLICT,
                "pull request changed; reload the diff",
            )
        };
        if self.pr.id != expected.id
            || self.pr.repo_id != expected.repo_id
            || self.pr.state != "open"
            || self.pr.source_repo_id != expected.source_repo_id
            || self.pr.source_branch != expected.source_branch
            || self.pr.target_branch != expected.target_branch
        {
            return Err(changed());
        }
        let target = self.git.resolve_branch_commit(&self.pr.target_branch);
        let (target, current_head) = tokio::join!(target, self.source_head());
        if target.map_err(unavailable)?.as_deref() != Some(target_tip)
            || current_head?.as_deref() != Some(head)
        {
            return Err(changed());
        }
        Ok(())
    }
}

pub(super) struct CapturedHead {
    current: Option<String>,
    targets_advertised_default: bool,
    _approval: Option<File>,
}

impl CapturedHead {
    pub(super) fn as_review_head<'a>(&'a self, expected: Option<&'a str>) -> ReviewHead<'a> {
        ReviewHead {
            expected: expected.unwrap_or_default(),
            current: self.current.as_deref(),
            targets_advertised_default: self.targets_advertised_default,
        }
    }
}

pub(super) async fn advertised_target(git: &ReadRepository, target: &str) -> Result<bool> {
    let (status, output) = git
        .read_output(&["symbolic-ref", "--quiet", "HEAD"])
        .await?;
    if status.code() == Some(1) {
        return Ok(false);
    }
    anyhow::ensure!(status.success(), "read advertised default branch");
    let head = std::str::from_utf8(&output).context("read symbolic repository HEAD")?;
    Ok(head
        .strip_suffix('\n')
        .and_then(|head| head.strip_prefix("refs/heads/"))
        == Some(target))
}
