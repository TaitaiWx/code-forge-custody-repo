mod blob;
mod catalog;
mod fs;
mod maintenance;
mod manifest;
mod maven;
mod npm;
mod oci;
mod pypi;
mod tokens;
mod upload;

pub(crate) use maintenance::{maintain_registry, try_storage_maintenance_lock};

use axum::{
    Router,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_store::{
    Identity, Package, PackageAccess, RegistryPublishCredential, RegistryResource, VerifiedPassword,
};
use zeroize::Zeroizing;

use super::{
    authentication::basic_credentials, private_response, repository::RepositoryState, write_auth,
};

pub(super) fn router(account_writes: bool) -> Router<RepositoryState> {
    catalog::router()
        .merge(tokens::router(account_writes))
        .merge(oci::router(account_writes))
        .merge(npm::router(account_writes))
        .merge(maven::router(account_writes))
        .merge(pypi::router(account_writes))
}

#[derive(Clone, Copy)]
enum Error {
    Missing,
    Unauthorized,
    Invalid,
    Unavailable,
}

impl Error {
    fn status(self) -> StatusCode {
        match self {
            Self::Missing => StatusCode::NOT_FOUND,
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::Invalid => StatusCode::BAD_REQUEST,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::Missing => "package or version not found",
            Self::Unauthorized => "registry authentication required",
            Self::Invalid => "invalid registry request",
            Self::Unavailable => "registry unavailable",
        }
    }
}

impl From<anyhow::Error> for Error {
    fn from(error: anyhow::Error) -> Self {
        eprintln!("registry request failed: {error:#}");
        Self::Unavailable
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let mut response = private_response((self.status(), self.message()).into_response());
        if matches!(self, Self::Unauthorized) {
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                axum::http::HeaderValue::from_static("Basic realm=\"forged\""),
            );
        }
        response
    }
}

async fn package(
    state: &RepositoryState,
    owner: &str,
    registry: &str,
    scope: &str,
    name: &str,
    viewer: Option<&Identity>,
) -> Result<Package, Error> {
    match state
        .store
        .package_access(owner, registry, scope, name, viewer)
        .await?
    {
        PackageAccess::Missing => Err(Error::Missing),
        PackageAccess::Private => Err(Error::Unauthorized),
        PackageAccess::Readable(package) => Ok(*package),
    }
}

async fn viewer(
    state: &RepositoryState,
    headers: &HeaderMap,
    write: bool,
) -> Result<Option<Identity>, Error> {
    Ok(authenticate(state, headers, write)
        .await?
        .map(|(actor, _)| actor))
}

enum Credential {
    Session(Zeroizing<String>),
    Token(Zeroizing<Vec<u8>>),
    Password(VerifiedPassword),
}

impl Credential {
    fn proof(&self) -> RegistryPublishCredential<'_> {
        match self {
            Self::Session(token) => RegistryPublishCredential::Session(token.as_str()),
            Self::Token(token) => RegistryPublishCredential::Token(token.as_slice()),
            Self::Password(proof) => RegistryPublishCredential::Password(proof),
        }
    }
}

async fn authenticate(
    state: &RepositoryState,
    headers: &HeaderMap,
    write: bool,
) -> Result<Option<(Identity, Credential)>, Error> {
    authenticate_resource(state, headers, write, RegistryResource::Unscoped).await
}

async fn token_actor(
    state: &RepositoryState,
    token: &[u8],
    write: bool,
    resource: RegistryResource<'_>,
) -> Result<(Identity, Credential), Error> {
    let actor = state
        .store
        .authenticate_registry_token(token, write, resource)
        .await?
        .ok_or(Error::Unauthorized)?;
    Ok((actor, Credential::Token(Zeroizing::new(token.to_vec()))))
}

async fn authenticate_resource(
    state: &RepositoryState,
    headers: &HeaderMap,
    write: bool,
    resource: RegistryResource<'_>,
) -> Result<Option<(Identity, Credential)>, Error> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let authorization = values.next().map(|value| value.as_bytes());
    if values.next().is_some() {
        return Err(Error::Invalid);
    }
    let Some(authorization) = authorization else {
        return match write_auth::session_token(headers) {
            Some(token) => Ok(state
                .store
                .identity_for_session(token)
                .await?
                .map(|actor| (actor, Credential::Session(Zeroizing::new(token.to_owned()))))),
            None => Ok(None),
        };
    };
    if authorization.len() > 8192 {
        return Err(Error::Invalid);
    }
    if let Some(token) = authorization.strip_prefix(b"Bearer ") {
        return token_actor(state, token, write, resource).await.map(Some);
    }
    let Some(credentials) = basic_credentials(authorization).map(Zeroizing::new) else {
        return Ok(None);
    };
    let Some(separator) = credentials.iter().position(|&byte| byte == b':') else {
        return Ok(None);
    };
    let secret = &credentials[separator + 1..];
    if secret.starts_with(b"fpr_") {
        return token_actor(state, secret, write, resource).await.map(Some);
    }
    let (Ok(username), Ok(secret)) = (
        std::str::from_utf8(&credentials[..separator]),
        std::str::from_utf8(secret),
    ) else {
        return Ok(None);
    };
    let (password, _secret) = state
        .authentication
        .verify_browser_password(username, Zeroizing::new(secret.to_owned()))
        .await
        .map_err(|_| Error::Unavailable)?;
    match password {
        Some(password) => Ok(state
            .store
            .authenticate_registry_password(&password)
            .await?
            .map(|actor| (actor, Credential::Password(password)))),
        None => Ok(None),
    }
}

async fn publisher(
    state: &RepositoryState,
    headers: &HeaderMap,
) -> Result<(Identity, Credential), Response> {
    let (actor, credential) = authenticate(state, headers, true)
        .await
        .map_err(Error::into_response)?
        .ok_or_else(|| Error::Unauthorized.into_response())?;
    if matches!(credential, Credential::Session(_)) {
        write_auth::require_mutation(
            &state.store,
            &actor,
            write_auth::Credential::Session,
            headers,
        )
        .await?;
    }
    Ok((actor, credential))
}

fn valid_segment(value: &str) -> bool {
    !value.is_empty()
        && !matches!(value, "." | "..")
        && value.len() <= 1024
        && !value.contains(['/', '\\'])
        && !value.chars().any(char::is_control)
}

fn escape_markup(value: &str) -> String {
    let mut escaped = String::new();
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other if !other.is_control() => escaped.push(other),
            _ => {}
        }
    }
    escaped
}
