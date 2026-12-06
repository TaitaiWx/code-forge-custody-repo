mod policy;

use std::{fs::File, future::Future, io, time::Duration};

use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post},
};
use forged_store::{
    AccountCredential, CiRequestContext, Identity, OrganizationEditor, OrganizationError,
    OrganizationLookup, OrganizationPermission, OrganizationReader, OrganizationRecord,
};
use serde::{Deserialize, Serialize};

use super::{
    api::RepositoryDto, api_error, private_response, read_json, repository::RepositoryState,
    write_auth,
};

const ORG_PATH: &str = "/api/orgs/{name}";
const SUBGROUP_PATH: &str = "/api/groups/subgroups";
const BODY_LIMIT: usize = 64 * 1024;
const EDIT_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let mut router = Router::new()
        .route(ORG_PATH, get(details))
        .route("/api/my/orgs", get(mine))
        .route(SUBGROUP_PATH, get(subgroups))
        .route("/api/groups/by-path", get(by_path))
        .merge(policy::router(writes));
    if writes {
        router = router
            .route("/api/orgs", post(create))
            .route(ORG_PATH, patch(update))
            .route("/api/orgs/{name}/members", post(add_member))
            .route("/api/orgs/{name}/members/{username}", delete(remove_member))
            .route(SUBGROUP_PATH, post(create_subgroup));
    }
    router
}

#[derive(Deserialize)]
struct OrgBody {
    #[serde(default)]
    name: String,
    description: Option<String>,
}

#[derive(Deserialize)]
struct SubgroupBody {
    #[serde(default)]
    parent_path: String,
    #[serde(flatten)]
    org: OrgBody,
}

#[derive(Deserialize)]
struct MemberBody {
    #[serde(default)]
    username: String,
    role: Option<String>,
}

#[derive(Deserialize)]
struct ParentPath {
    #[serde(default)]
    parent_path: String,
}

#[derive(Deserialize)]
struct GroupPath {
    #[serde(default)]
    path: String,
}

#[derive(Serialize)]
struct OrganizationDto {
    id: i64,
    name: String,
    description: String,
    created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<i64>,
}

impl From<OrganizationRecord> for OrganizationDto {
    fn from(org: OrganizationRecord) -> Self {
        let created_at = org.created_at_seconds();
        Self {
            id: org.id,
            name: org.name,
            description: org.description,
            created_at,
            parent_id: org.parent_id,
        }
    }
}

fn path_parameter<'a>(path: &'a str, message: &'static str) -> Result<&'a str, Response> {
    let path = path.trim_matches('/');
    if path.is_empty() {
        return Err(api_error(StatusCode::BAD_REQUEST, message));
    }
    Ok(path)
}

async fn details(
    State(state): State<RepositoryState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let result = reader(&state, &headers)
        .await?
        .details(&name)
        .await
        .map_err(error)?;
    let repos: Vec<_> = result
        .repos
        .into_iter()
        .map(RepositoryDto::summary)
        .collect();
    Ok(json(
        StatusCode::OK,
        serde_json::json!({
            "org": OrganizationDto::from(result.org), "members": result.members, "repos": repos,
        }),
    ))
}

async fn mine(
    State(state): State<RepositoryState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let result = reader(&state, &headers)
        .await?
        .mine()
        .await
        .map_err(error)?;
    let orgs: Vec<_> = result
        .into_iter()
        .map(|org| OrganizationDto {
            parent_id: None,
            ..org.into()
        })
        .collect();
    Ok(json(StatusCode::OK, orgs))
}

async fn by_path(
    State(state): State<RepositoryState>,
    Query(input): Query<GroupPath>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let path = path_parameter(&input.path, "path query parameter required")?;
    let result = reader(&state, &headers)
        .await?
        .resolve(OrganizationLookup::Path(path))
        .await
        .map_err(error)?;
    Ok(json(StatusCode::OK, result))
}

async fn subgroups(
    State(state): State<RepositoryState>,
    Query(input): Query<ParentPath>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let path = path_parameter(&input.parent_path, "parent_path query parameter required")?;
    let result = reader(&state, &headers)
        .await?
        .subgroups(path)
        .await
        .map_err(error)?;
    Ok(json(StatusCode::OK, result))
}

async fn create(
    State(state): State<RepositoryState>,
    request: Request,
) -> Result<Response, Response> {
    let actor = Mutation::identify(&state, &request).await?;
    let body: OrgBody = read_json(request, BODY_LIMIT).await?;
    let org = state
        .store
        .create_organization(
            &body.name,
            body.description.as_deref().unwrap_or_default(),
            actor.credential()?,
            &actor.context(),
        )
        .await
        .map_err(error)?;
    Ok(json(StatusCode::CREATED, OrganizationDto::from(org)))
}

async fn create_subgroup(
    State(state): State<RepositoryState>,
    request: Request,
) -> Result<Response, Response> {
    let actor = Mutation::identify(&state, &request).await?;
    let body: SubgroupBody = read_json(request, BODY_LIMIT).await?;
    let parent = path_parameter(&body.parent_path, "parent_path required")?;
    let (_lock, editor) = actor
        .editor(
            &state,
            OrganizationLookup::Path(parent),
            OrganizationPermission::InheritedAdmin,
        )
        .await?;
    let org = editor
        .create_subgroup(
            &body.org.name,
            body.org.description.as_deref().unwrap_or_default(),
        )
        .await
        .map_err(error)?;
    Ok(json(StatusCode::CREATED, org))
}

async fn update(
    State(state): State<RepositoryState>,
    Path(name): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let actor = Mutation::identify(&state, &request).await?;
    let body: OrgBody = read_json(request, BODY_LIMIT).await?;
    let (_lock, editor) = actor
        .editor(
            &state,
            OrganizationLookup::Name(&name),
            OrganizationPermission::DirectAdmin,
        )
        .await?;
    let org = editor
        .update_description(body.description.as_deref().unwrap_or_default())
        .await
        .map_err(error)?;
    Ok(json(StatusCode::OK, OrganizationDto::from(org)))
}

async fn add_member(
    State(state): State<RepositoryState>,
    Path(name): Path<String>,
    request: Request,
) -> Result<StatusCode, Response> {
    let actor = Mutation::identify(&state, &request).await?;
    let body: MemberBody = read_json(request, BODY_LIMIT).await?;
    let (_lock, editor) = actor
        .editor(
            &state,
            OrganizationLookup::Name(&name),
            OrganizationPermission::DirectAdmin,
        )
        .await?;
    editor
        .change_member(
            &body.username,
            Some(body.role.as_deref().unwrap_or("member")),
        )
        .await
        .map_err(error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_member(
    State(state): State<RepositoryState>,
    Path((name, username)): Path<(String, String)>,
    request: Request,
) -> Result<StatusCode, Response> {
    let actor = Mutation::identify(&state, &request).await?;
    let (_lock, editor) = actor
        .editor(
            &state,
            OrganizationLookup::Name(&name),
            OrganizationPermission::DirectAdmin,
        )
        .await?;
    editor.change_member(&username, None).await.map_err(error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn reader(
    state: &RepositoryState,
    headers: &HeaderMap,
) -> Result<OrganizationReader, Response> {
    let (actor, method) = write_auth::identify(&state.store, headers)
        .await?
        .ok_or_else(unauthorized)?;
    state
        .store
        .begin_organization_read(actor.id, method.account(headers).ok_or_else(unauthorized)?)
        .await
        .map_err(error)
}

struct Mutation {
    actor: Identity,
    method: write_auth::Credential,
    headers: HeaderMap,
    ip: String,
}

impl Mutation {
    fn identify<'a>(
        state: &'a RepositoryState,
        request: &Request,
    ) -> impl Future<Output = Result<Self, Response>> + Send + use<'a> {
        let headers = request.headers().clone();
        let ip = write_auth::BrowserTransport::peer(request)
            .map(|ip| ip.to_string())
            .unwrap_or_default();
        async move {
            let (actor, method) = write_auth::identify(&state.store, &headers)
                .await?
                .ok_or_else(unauthorized)?;
            write_auth::require_mutation(&state.store, &actor, method, &headers).await?;
            Ok(Self {
                actor,
                method,
                headers,
                ip,
            })
        }
    }

    fn credential(&self) -> Result<AccountCredential<'_>, Response> {
        self.method.account(&self.headers).ok_or_else(unauthorized)
    }

    fn context(&self) -> CiRequestContext<'_> {
        CiRequestContext {
            actor: &self.actor,
            ip: &self.ip,
            user_agent: self
                .headers
                .get(header::USER_AGENT)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default(),
        }
    }

    async fn editor<'a>(
        &'a self,
        state: &RepositoryState,
        lookup: OrganizationLookup<'_>,
        permission: OrganizationPermission,
    ) -> Result<(File, OrganizationEditor<'a>), Response> {
        let root = state
            .store
            .begin_organization_read(self.actor.id, self.credential()?)
            .await
            .map_err(error)?
            .edit_root(lookup, permission)
            .await
            .map_err(error)?;
        let lock =
            forged_git::lock_organization_approval_edit(state.repositories(), root, EDIT_TIMEOUT)
                .await
                .map_err(lock_error)?;
        let editor = state
            .store
            .begin_organization_edit(
                lookup,
                root,
                permission,
                self.credential()?,
                &self.context(),
            )
            .await
            .map_err(error)?;
        Ok((lock, editor))
    }
}

fn lock_error(error: anyhow::Error) -> Response {
    if error
        .downcast_ref::<io::Error>()
        .is_some_and(|error| error.kind() == io::ErrorKind::WouldBlock)
    {
        let mut response = api_error(
            StatusCode::CONFLICT,
            "organization policy is in use; retry shortly",
        );
        response.headers_mut().insert(
            header::RETRY_AFTER,
            axum::http::HeaderValue::from_static("1"),
        );
        return response;
    }
    eprintln!("organization policy lock unavailable: {error:#}");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "could not lock organization policy",
    )
}

fn json(status: StatusCode, value: impl Serialize) -> Response {
    private_response((status, Json(value)).into_response())
}

fn unauthorized() -> Response {
    api_error(StatusCode::UNAUTHORIZED, "unauthorized")
}

fn error(error: OrganizationError) -> Response {
    match error {
        OrganizationError::Unauthorized => unauthorized(),
        OrganizationError::Forbidden => {
            api_error(StatusCode::FORBIDDEN, "organization permission required")
        }
        OrganizationError::NotFound => api_error(StatusCode::NOT_FOUND, "organization not found"),
        OrganizationError::UserNotFound => api_error(StatusCode::NOT_FOUND, "user not found"),
        OrganizationError::NoMembership => api_error(
            StatusCode::BAD_REQUEST,
            "user is not an organization member",
        ),
        OrganizationError::NameTaken => api_error(
            StatusCode::BAD_REQUEST,
            "organization name is already in use",
        ),
        OrganizationError::Invalid(message) => api_error(StatusCode::BAD_REQUEST, message),
        OrganizationError::Maintenance => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ),
        OrganizationError::ScopeChanged => {
            api_error(StatusCode::CONFLICT, "organization scope changed")
        }
        OrganizationError::Database(error) => {
            eprintln!("organization operation unavailable: {error:#}");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "organization operation unavailable",
            )
        }
    }
}
