use anyhow::Context;
use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use forged_git::{PublicationError, Tag, TagError, scan_push_secrets, valid_tag_name};
use forged_store::{
    Identity, PipelineControlError, RunnerScope, SecretProtectionMode, TagPermissions, TagWrite,
    TagWriteError, TagWritePolicy, tag_permissions,
};
use serde::{Deserialize, Serialize};

use crate::http::{
    api_error,
    git_changes::{check_storage, check_web_write_secrets},
    private_response, read_json, write_auth,
};

use super::{
    RepositoryState, identify, lock_write_policy, protections::AuditMetadata, unavailable,
};

const MAX_TAG_REQUEST: usize = 8 << 10;
const PATH: &str = "/api/repos/{owner}/{name}/tags";

pub(in crate::http) fn router(writes: bool) -> Router<RepositoryState> {
    let routes = get(list);
    let routes = if writes {
        routes.post(change).delete(change)
    } else {
        routes
    };
    Router::new().route(PATH, routes)
}

#[derive(Serialize)]
struct TagResponse {
    #[serde(flatten)]
    tag: Tag,
    protected: bool,
    can_delete: bool,
}

impl TagResponse {
    fn new(tag: Tag, permissions: TagPermissions) -> Self {
        Self {
            tag,
            protected: permissions.protected,
            can_delete: permissions.can_delete,
        }
    }
}

async fn list(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = state.authorize(&headers, &owner, &name, false).await?;
    let (repo, git) = state
        .open_authorized(repo, actor.as_ref().map(|identity| identity.id), false)
        .await?;
    let can_admin = if let Some(actor) = actor.filter(|_| !repo.is_archived) {
        state
            .store
            .runner_scope_access(
                actor.id,
                &RunnerScope {
                    repo_id: Some(repo.id),
                    org_id: None,
                },
            )
            .await
            .map_err(unavailable)?
            .can_admin
    } else {
        false
    };
    let rules = state
        .store
        .tag_protection_rules(repo.id)
        .await
        .map_err(unavailable)?;
    let tags = git.list_tags().await.map_err(unavailable)?;
    let body: Vec<_> = tags
        .into_iter()
        .map(|tag| {
            let permissions = tag_permissions(&rules, &tag.name, can_admin);
            TagResponse::new(tag, permissions)
        })
        .collect();
    Ok(private_response(Json(body).into_response()))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct TagRequest {
    name: String,
    target: String,
    object_id: String,
}

struct TagMutation {
    actor: Identity,
    credential: write_auth::Credential,
    headers: HeaderMap,
    audit: AuditMetadata,
    operation: TagWrite,
    input: TagRequest,
}

async fn change(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, credential) = identify(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, credential, &headers).await?;
    let repo = state.lookup(&owner, &name, Some(actor.id), false).await?;
    if repo.is_archived {
        return Err(api_error(StatusCode::FORBIDDEN, "repository is archived"));
    }
    let audit = AuditMetadata::from_request(&request);
    let (operation, input) = if request.method() == Method::DELETE {
        let Query(query) = Query::<TagRequest>::try_from_uri(request.uri())
            .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid tag request"))?;
        (TagWrite::Delete, query)
    } else {
        (TagWrite::Create, read_json(request, MAX_TAG_REQUEST).await?)
    };
    if !valid_tag_name(&input.name) {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid tag name"));
    }
    let writes = state
        .uploads
        .clone()
        .ok_or_else(crate::http::writes_unavailable)?;
    let change = TagMutation {
        actor,
        credential,
        headers,
        audit,
        operation,
        input,
    };
    writes
        .spawn(apply(state, repo, change))
        .await
        .map_err(|error| unavailable(error.into()))?
}

async fn apply(
    state: RepositoryState,
    repo: forged_store::ReadableRepository,
    change: TagMutation,
) -> Result<Response, Response> {
    let TagMutation {
        actor,
        credential,
        headers,
        audit,
        operation,
        input,
    } = change;
    let _policy = lock_write_policy(&state, repo.id).await?;
    let (repo, git) = state.open_authorized(repo, Some(actor.id), false).await?;
    let auth = || {
        credential
            .account(&headers)
            .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "authorization changed"))
    };
    state
        .store
        .preflight_tag_write(&repo, &actor, auth()?, operation, &input.name)
        .await
        .map_err(policy_error)?;

    let mut publication_policy = None;
    let mut object_id = input.object_id;
    if matches!(operation, TagWrite::Create) {
        let target = if input.target.is_empty() {
            format!("refs/heads/{}", repo.default_branch)
        } else {
            input.target
        };
        object_id = git.resolve_tag_target(&target).await.map_err(git_error)?;
        let secret_mode = state
            .store
            .repo_secret_protection(repo.id)
            .await
            .map_err(unavailable)?;
        if secret_mode != SecretProtectionMode::Disabled {
            let scan = scan_push_secrets(
                state.repositories(),
                git.as_ref(),
                None,
                std::slice::from_ref(&object_id),
            )
            .await;
            check_web_write_secrets(&state, repo.id, &actor.username, secret_mode, scan).await?;
        }
        let storage = check_storage(&state, repo.id, git.as_ref()).await?;
        publication_policy = Some(TagWritePolicy {
            secret_mode,
            storage,
        });
    }
    let executable = std::env::current_exe()
        .context("find the Git journal hook")
        .map_err(unavailable)?;
    let reservation = state
        .store
        .reserve_tag_write(
            &repo,
            &actor,
            auth()?,
            operation,
            &input.name,
            publication_policy,
        )
        .await
        .map_err(policy_error)?;
    let response = match operation {
        TagWrite::Create => {
            let tag = git
                .create_tag(&executable, &actor.username, &input.name, &object_id)
                .await
                .map_err(git_error)?;
            (
                StatusCode::CREATED,
                Json(TagResponse::new(tag, reservation.permissions())),
            )
                .into_response()
        }
        TagWrite::Delete => {
            git.delete_tag(&executable, &actor.username, &input.name, &object_id)
                .await
                .map_err(git_error)?;
            StatusCode::NO_CONTENT.into_response()
        }
    };
    if let Err(error) = reservation
        .finish(&repo, &audit.for_actor(&actor), &object_id)
        .await
    {
        eprintln!(
            "tag {} published in repository {} but its audit was not confirmed: {error:#}",
            input.name, repo.id
        );
    }
    Ok(private_response(response))
}

fn policy_error(error: TagWriteError) -> Response {
    match error {
        TagWriteError::CredentialChanged => {
            api_error(StatusCode::UNAUTHORIZED, "authorization changed")
        }
        TagWriteError::Archived => api_error(StatusCode::FORBIDDEN, "repository is archived"),
        TagWriteError::AdminOnly => {
            api_error(StatusCode::FORBIDDEN, "repository administrator required")
        }
        TagWriteError::PolicyChanged
        | TagWriteError::Repository(PipelineControlError::RepositoryChanged) => api_error(
            StatusCode::CONFLICT,
            "repository or tag policy changed; reload and retry",
        ),
        TagWriteError::Repository(PipelineControlError::RepositoryNotFound) => {
            api_error(StatusCode::NOT_FOUND, "repo not found")
        }
        TagWriteError::Repository(PipelineControlError::Forbidden) => {
            api_error(StatusCode::FORBIDDEN, "repository write access required")
        }
        TagWriteError::Repository(PipelineControlError::ProtectedTag) => api_error(
            StatusCode::FORBIDDEN,
            "protected tag requires an authorized publisher",
        ),
        TagWriteError::Repository(PipelineControlError::Maintenance(message)) => private_response(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": message})),
            )
                .into_response(),
        ),
        TagWriteError::Repository(
            PipelineControlError::Unavailable(error)
            | PipelineControlError::TagPolicyUnavailable(error),
        ) => unavailable(error),
        error => {
            eprintln!("could not authorize tag update: {error:?}");
            api_error(StatusCode::SERVICE_UNAVAILABLE, "could not update tag")
        }
    }
}

fn git_error(error: anyhow::Error) -> Response {
    match error.downcast_ref::<TagError>() {
        Some(TagError::InvalidName) => api_error(StatusCode::BAD_REQUEST, "invalid tag name"),
        Some(TagError::InvalidObjectId) => {
            api_error(StatusCode::BAD_REQUEST, "invalid tag object ID")
        }
        Some(TagError::NotFound) => {
            api_error(StatusCode::NOT_FOUND, "tag or target commit not found")
        }
        Some(TagError::RefChanged) => api_error(
            StatusCode::CONFLICT,
            "tag already exists or points to a different object",
        ),
        None if matches!(
            error.downcast_ref(),
            Some(PublicationError::OutcomeUnknown { .. })
        ) =>
        {
            eprintln!("tag publication is pending: {error:#}");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "tag update outcome is pending journal recovery",
            )
        }
        None => unavailable(error),
    }
}
