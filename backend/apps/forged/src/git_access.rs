use std::{path::Path, time::Duration};

use forged_git::ReadRepository;
use forged_store::{ReadableRepository, RepoRead, Store};

pub(crate) const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(crate) enum AccessError {
    NotFound,
    Forbidden,
    Unauthenticated,
    Moved,
    Unavailable(anyhow::Error),
}

pub(crate) async fn lookup(
    store: &Store,
    namespace: &str,
    name: &str,
    actor: Option<i64>,
) -> Result<ReadableRepository, AccessError> {
    validate(namespace, name)?;
    access(store.read_repository(namespace, name, actor).await)
}

pub(crate) fn validate(namespace: &str, name: &str) -> Result<(), AccessError> {
    if !namespace.split('/').all(slug_component) || !slug_component(name) {
        return Err(AccessError::NotFound);
    }
    Ok(())
}

pub(crate) fn access(result: anyhow::Result<RepoRead>) -> Result<ReadableRepository, AccessError> {
    match result {
        Ok(RepoRead::Allowed(repository)) => Ok(repository),
        Ok(RepoRead::NotFound) => Err(AccessError::NotFound),
        Ok(RepoRead::Forbidden) => Err(AccessError::Forbidden),
        Ok(RepoRead::Unauthenticated) => Err(AccessError::Unauthenticated),
        Err(error) => Err(AccessError::Unavailable(error)),
    }
}

pub(crate) async fn open_authorized(
    store: &Store,
    root: &Path,
    authorized: ReadableRepository,
    actor: Option<i64>,
) -> Result<(ReadableRepository, ReadRepository), AccessError> {
    validate(&authorized.namespace, &authorized.name)?;
    let lock = forged_git::lock_repository_for_read(root, authorized.id, LOCK_TIMEOUT)
        .await
        .map_err(AccessError::Unavailable)?;
    // Recheck the current path and access with the location held stable.
    let current = access(store.recheck_repository(&authorized, actor).await)?;
    if (current.id, &current.namespace, &current.name)
        != (authorized.id, &authorized.namespace, &authorized.name)
    {
        return Err(AccessError::Moved);
    }
    let repository = lock
        .open(&current.namespace, &current.name)
        .await
        .map_err(AccessError::Unavailable)?
        .ok_or(AccessError::NotFound)?;
    Ok((current, repository))
}

fn slug_component(value: &str) -> bool {
    !value.is_empty()
        && !matches!(value, "." | "..")
        && !value.contains(['/', '\\'])
        && !value.chars().any(char::is_control)
}
