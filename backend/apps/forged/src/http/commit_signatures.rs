use std::{sync::Arc, time::Duration};

use anyhow::Result;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use forged_git::{CommitSignature, MAX_GPG_KEY_BYTES};
use forged_store::Store;
use serde::Serialize;
use tokio::{
    sync::{Semaphore, SemaphorePermit},
    time::timeout,
};

use super::{
    api_error, private_response, repository::RepositoryState, repository_diffs::commit_error,
};

const PAGE_SIZE: i64 = 16;
static VERIFY_SLOTS: Semaphore = Semaphore::const_new(4);

pub(super) fn router() -> Router<RepositoryState> {
    Router::new().route(
        "/api/repos/{owner}/{name}/commits/{hash}/verify",
        get(verify),
    )
}

#[derive(Default, Serialize)]
struct Verification {
    signed: bool,
    verified: bool,
    signer: String,
    method: &'static str,
}

async fn verify(
    State(state): State<RepositoryState>,
    Path((owner, name, hash)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (_, git) = state.open_browse(&headers, &owner, &name).await?;
    let slot = Arc::new(VERIFY_SLOTS.try_acquire().map_err(|_| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "verification capacity is in use",
        )
    })?);
    let result = match git.commit_signature(&hash).await.map_err(commit_error)? {
        CommitSignature::Unsigned => Verification::default(),
        CommitSignature::Unsupported => Verification {
            signed: true,
            ..Verification::default()
        },
        CommitSignature::Gpg { signature, payload } => match CommitSignature::issuers(&signature) {
            Ok(issuers) => {
                let signer = timeout(
                    Duration::from_secs(8),
                    resolve_signer(
                        &state.store,
                        &issuers,
                        signature.into(),
                        payload.into(),
                        slot,
                    ),
                )
                .await
                .map_err(|_| api_error(StatusCode::SERVICE_UNAVAILABLE, "verification timed out"))?
                .map_err(|error| {
                    eprintln!("could not verify commit signature: {error:#}");
                    api_error(StatusCode::SERVICE_UNAVAILABLE, "verification unavailable")
                })?;
                Verification {
                    signed: true,
                    verified: signer.is_some(),
                    signer: signer.unwrap_or_default(),
                    method: "gpg",
                }
            }
            Err(_) => Verification {
                signed: true,
                method: "gpg",
                ..Verification::default()
            },
        },
    };
    Ok(private_response(Json(result).into_response()))
}

async fn resolve_signer(
    store: &Store,
    issuers: &[String],
    signature: Arc<[u8]>,
    payload: Arc<[u8]>,
    slot: Arc<SemaphorePermit<'static>>,
) -> Result<Option<String>> {
    for legacy in [false, true] {
        let mut after_id = 0;
        loop {
            let limit = MAX_GPG_KEY_BYTES as i64;
            let keys = if legacy {
                store.legacy_gpg_keys(after_id, limit, PAGE_SIZE).await?
            } else {
                store
                    .indexed_gpg_keys(issuers, after_id, limit, PAGE_SIZE)
                    .await?
            };
            let Some(last) = keys.last() else { break };
            after_id = last.id;
            let end = keys.len() < PAGE_SIZE as usize;
            let certs: Vec<_> = keys.into_iter().map(|key| key.public_key).collect();
            let (signature, payload, slot) = (
                Arc::clone(&signature),
                Arc::clone(&payload),
                Arc::clone(&slot),
            );
            let signer = tokio::task::spawn_blocking(move || {
                let _slot = slot;
                CommitSignature::verify_gpg(&signature, &payload, &certs)
            })
            .await?;
            if signer.is_some() {
                return Ok(signer);
            }
            if end {
                break;
            }
        }
    }
    Ok(None)
}
