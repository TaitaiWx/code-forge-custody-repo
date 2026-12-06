use axum::{
    Router,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, put},
};
use forged_store::{
    OrganizationLookup, OrganizationPermission, OrganizationPolicySettings, SecretProtectionMode,
};
use serde::Deserialize;

use super::{
    BODY_LIMIT, GroupPath, Mutation, RepositoryState, api_error, error, json, path_parameter,
    read_json, reader,
};

const ORG_POLICY: &str = "/api/orgs/{name}/policy";
const SECRET_PROTECTION: &str = "/api/groups/secret-protection";
const MERGE_APPROVALS: &str = "/api/groups/merge-approvals";
const GROUP_BODY_LIMIT: usize = 4096;

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let mut router = Router::new()
        .route(ORG_POLICY, get(policy))
        .route(SECRET_PROTECTION, get(secret_protection))
        .route(MERGE_APPROVALS, get(merge_approvals));
    if writes {
        router = router
            .route(ORG_POLICY, put(update_policy))
            .route(SECRET_PROTECTION, put(set_secret_protection))
            .route(MERGE_APPROVALS, put(set_merge_approval));
    }
    router
}

async fn policy(
    State(state): State<RepositoryState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let policy = reader(&state, &headers)
        .await?
        .policy(&name)
        .await
        .map_err(error)?;
    Ok(json(StatusCode::OK, policy))
}

async fn update_policy(
    State(state): State<RepositoryState>,
    Path(name): Path<String>,
    request: Request,
) -> Result<StatusCode, Response> {
    let actor = Mutation::identify(&state, &request).await?;
    let settings: OrganizationPolicySettings = read_json(request, BODY_LIMIT).await?;
    let (_lock, editor) = actor
        .editor(
            &state,
            OrganizationLookup::Name(&name),
            OrganizationPermission::DirectOwner,
        )
        .await?;
    editor.update_policy(settings).await.map_err(error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn secret_protection(
    State(state): State<RepositoryState>,
    Query(input): Query<GroupPath>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let path = path_parameter(&input.path, "path query parameter required")?;
    let policy = reader(&state, &headers)
        .await?
        .secret_protection(path)
        .await
        .map_err(error)?;
    Ok(json(StatusCode::OK, policy))
}

#[derive(Deserialize)]
struct SecretProtectionBody {
    mode: String,
}

async fn set_secret_protection(
    State(state): State<RepositoryState>,
    Query(input): Query<GroupPath>,
    request: Request,
) -> Result<Response, Response> {
    let path = path_parameter(&input.path, "path query parameter required")?;
    let actor = Mutation::identify(&state, &request).await?;
    let body: SecretProtectionBody = read_json(request, GROUP_BODY_LIMIT).await?;
    let mode = SecretProtectionMode::parse(&body.mode).map_err(|_| {
        api_error(
            StatusCode::BAD_REQUEST,
            "mode must be disabled, monitor, or block",
        )
    })?;
    let (_lock, editor) = actor
        .editor(
            &state,
            OrganizationLookup::Path(path),
            OrganizationPermission::InheritedAdmin,
        )
        .await?;
    let policy = editor.set_secret_protection(mode).await.map_err(error)?;
    Ok(json(StatusCode::OK, policy))
}

async fn merge_approvals(
    State(state): State<RepositoryState>,
    Query(input): Query<GroupPath>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let path = path_parameter(&input.path, "path query parameter required")?;
    let policy = reader(&state, &headers)
        .await?
        .merge_approvals(path)
        .await
        .map_err(error)?;
    Ok(json(StatusCode::OK, policy))
}

#[derive(Deserialize)]
struct MergeApprovalBody {
    #[serde(default)]
    branch: String,
    required_approvals: i64,
}

async fn set_merge_approval(
    State(state): State<RepositoryState>,
    Query(input): Query<GroupPath>,
    request: Request,
) -> Result<Response, Response> {
    let path = path_parameter(&input.path, "path query parameter required")?;
    let actor = Mutation::identify(&state, &request).await?;
    let body: MergeApprovalBody = read_json(request, GROUP_BODY_LIMIT).await?;
    if !(0..=100).contains(&body.required_approvals) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "required_approvals must be between 0 and 100",
        ));
    }
    if body.required_approvals > 0
        && !body.branch.is_empty()
        && !forged_git::valid_stored_branch_name(&body.branch)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "provide a valid target branch name",
        ));
    }
    let (_lock, editor) = actor
        .editor(
            &state,
            OrganizationLookup::Path(path),
            OrganizationPermission::InheritedAdmin,
        )
        .await?;
    let policy = editor
        .set_merge_approval(&body.branch, body.required_approvals)
        .await
        .map_err(error)?;
    Ok(json(StatusCode::OK, policy))
}
