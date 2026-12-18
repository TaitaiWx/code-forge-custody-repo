use std::{collections::BTreeMap, time::Duration};

use anyhow::Context;
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;

use crate::ci_secret_crypto;

use super::{RunnerService, api_error, lease_lost, private_response, source, store_unavailable};

const VARIABLES_MAX_BYTES: usize = 4 << 20;
const BRANCH_POLICY_LOCK_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) async fn variables(
    State(state): State<RunnerService>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (access, job) = state.running_job(&headers, &id).await?;
    if !job.has_secrets
        || !matches!(
            job.trigger.as_str(),
            "push" | "manual" | "schedule" | "redeploy"
        )
    {
        return Ok(empty());
    }

    // Transfers and policy editors acquire the queue lock before the
    // location lock. Keep the protected-branch rules stable until we reply.
    let _policy_lock = if state.protect_secrets {
        let guard = forged_git::lock_repository_receive_policy(
            &state.repositories,
            job.repo_id,
            BRANCH_POLICY_LOCK_TIMEOUT,
        )
        .await
        .map_err(store_unavailable)?;
        let (current, repository) = source::open_repository(&state, &access, &job).await?;
        if current.pipeline_id != job.pipeline_id
            || current.repo_id != job.repo_id
            || current.commit_sha != job.commit_sha
            || current.reference != job.reference
        {
            return Err(lease_lost());
        }
        let branch = current
            .reference
            .strip_prefix("refs/heads/")
            .unwrap_or(&current.reference);
        if branch.is_empty()
            || (branch == current.reference && branch.starts_with("refs/"))
            || !source::valid_revision(&current.commit_sha)
        {
            return Ok(empty());
        }
        let reference = format!("refs/heads/{branch}");
        let head = repository
            .direct_ref_object_id(&reference)
            .await
            .map_err(store_unavailable)?;
        if !head.is_some_and(|head| head.eq_ignore_ascii_case(&current.commit_sha))
            || !state
                .store
                .protected_ci_branch(job.repo_id, branch)
                .await
                .map_err(store_unavailable)?
        {
            return Ok(empty());
        }
        Some((guard, repository, reference))
    } else {
        None
    };

    let encrypted = state
        .store
        .encrypted_ci_secrets(job.repo_id)
        .await
        .map_err(store_unavailable)?;
    if encrypted.is_empty() {
        return Ok(empty());
    }
    let key = ci_secret_crypto::load_key(&state.data_dir)
        .await
        .map_err(key_unavailable)?;
    let mut values = BTreeMap::new();
    for (name, ciphertext) in encrypted {
        if let Some(value) = ci_secret_crypto::decrypt(&key, &ciphertext) {
            values.insert(name, value);
        }
    }
    if let Some((_, repository, reference)) = &_policy_lock {
        let head = repository
            .direct_ref_object_id(reference)
            .await
            .map_err(store_unavailable)?;
        if !head.is_some_and(|head| head.eq_ignore_ascii_case(&job.commit_sha)) {
            return Ok(empty());
        }
    }
    let current = state.context(&access).await?;
    if current.pipeline_id != job.pipeline_id
        || current.repo_id != job.repo_id
        || current.commit_sha != job.commit_sha
        || current.reference != job.reference
        || current.trigger != job.trigger
    {
        return Err(lease_lost());
    }
    let secrets: BTreeMap<_, _> = values
        .iter()
        .map(|(key, value)| (key, value.as_str()))
        .collect();
    #[derive(serde::Serialize)]
    struct Variables<'a> {
        secrets: BTreeMap<&'a String, &'a str>,
    }
    let response = serde_json::to_vec(&Variables { secrets })
        .context("encode runner secrets")
        .map_err(store_unavailable)?;
    if response.len() > VARIABLES_MAX_BYTES {
        return Err(api_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "CI variables exceed Runner limits",
        ));
    }
    Ok(private_response(
        ([(header::CONTENT_TYPE, "application/json")], response).into_response(),
    ))
}

fn empty() -> Response {
    private_response(Json(json!({"secrets": {}})).into_response())
}

fn key_unavailable(error: anyhow::Error) -> Response {
    eprintln!("CI key unavailable: {error:#}");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "could not load CI variables",
    )
}
