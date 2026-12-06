use std::sync::Arc;

use axum::{
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use forged_store::{Identity, LocalPassword, Store, VerifiedPassword};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use zeroize::Zeroizing;

#[derive(Clone)]
pub(super) struct Authentication {
    store: Store,
    password_slots: Arc<Semaphore>,
}

impl Authentication {
    pub(super) fn new(store: Store) -> Self {
        Self {
            store,
            // Argon2 is CPU- and memory-intensive. Queue neither the request
            // nor an unbounded number of hashing tasks if all slots are busy.
            password_slots: Arc::new(Semaphore::new(4)),
        }
    }

    pub(super) fn password_slot(&self) -> Result<OwnedSemaphorePermit, AuthError> {
        self.password_slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| AuthError::Busy)
    }

    pub(super) async fn verify_browser_password(
        &self,
        username: &str,
        secret: Zeroizing<String>,
    ) -> Result<(Option<VerifiedPassword>, Zeroizing<String>), AuthError> {
        let record = self.store.local_password(username).await?;
        let slot = self.password_slot()?;
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            let verified = match record {
                Some(record) => record.verify(secret.as_bytes()),
                None => {
                    LocalPassword::mask_unknown_account(secret.as_bytes());
                    None
                }
            };
            (verified, secret)
        })
        .await
        .map_err(|error| AuthError::Unavailable(error.into()))
    }

    pub(super) async fn identify(
        &self,
        headers: &HeaderMap,
        basic_allowed: bool,
    ) -> Result<Option<Identity>, AuthError> {
        let authorization = super::write_auth::authorization_value(headers);
        if let Some(token) = authorization.and_then(|v| v.strip_prefix(b"Bearer ")) {
            if let Some(user) = self.store.identity_for_token(token).await? {
                return Ok(Some(user));
            }
        }
        if let Some(session) = super::write_auth::session_token(headers) {
            if let Some(user) = self.store.identity_for_session(session).await? {
                return Ok(Some(user));
            }
        }
        if !basic_allowed {
            return Ok(None);
        }

        let Some(credentials) = authorization.and_then(basic_credentials) else {
            return Ok(None);
        };
        let Some(separator) = credentials.iter().position(|&ch| ch == b':') else {
            return Ok(None);
        };
        let secret = &credentials[separator + 1..];
        if let Some(user) = self.store.identity_for_token(secret).await? {
            return Ok(Some(user));
        }
        let Ok(username) = std::str::from_utf8(&credentials[..separator]) else {
            return Ok(None);
        };
        let Some(record) = self.store.local_password(username).await? else {
            return Ok(None);
        };
        let slot = self.password_slot()?;
        let verified = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            record.verify(&credentials[separator + 1..])
        })
        .await
        .map_err(|error| AuthError::Unavailable(error.into()))?;

        match verified {
            Some(verified) => Ok(self.store.identity_for_checked_password(verified).await?),
            None => Ok(None),
        }
    }
}

pub(super) enum AuthError {
    Busy,
    Unavailable(anyhow::Error),
}

impl From<anyhow::Error> for AuthError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        match self {
            Self::Busy => (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, "1")],
                "authentication is busy\n",
            )
                .into_response(),
            Self::Unavailable(error) => {
                eprintln!("authentication unavailable: {error}");
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "authentication unavailable\n",
                )
                    .into_response()
            }
        }
    }
}

pub(super) fn basic_credentials(authorization: &[u8]) -> Option<Vec<u8>> {
    let scheme = authorization.get(..6)?;
    if !scheme.eq_ignore_ascii_case(b"Basic ") {
        return None;
    }
    STANDARD.decode(&authorization[6..]).ok()
}
