use std::{net::SocketAddr, time::Duration};

use axum::{
    extract::{ConnectInfo, Request},
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use forged_git::{RepositoryProvisionError, StagedRepository};
use forged_store::{
    AccountCredential, Identity, ImportAdmission, ImportDestination, ImportPreview,
    ImportedRepository, LoginContext, RepositoryCreationError, Store,
};
use futures_util::{StreamExt, pin_mut, stream};
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;
use url::Url;
use zeroize::Zeroizing;

use super::{
    RepositoryState, api_error, creation_error, identify, import_unavailable, transport, write_auth,
};

const CONCURRENT_CLONES: usize = 4;
const IMPORT_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const PUBLICATION_WAIT: Duration = Duration::from_secs(30 * 60);
const RENEWAL_INTERVAL: Duration = Duration::from_secs(30);
static IMPORT_SLOTS: Semaphore = Semaphore::const_new(CONCURRENT_CLONES);
static BATCH_SLOTS: Semaphore = Semaphore::const_new(4);

enum Credential {
    Personal(Zeroizing<Vec<u8>>),
    Session(Zeroizing<String>),
}

impl Credential {
    fn from_headers(headers: &HeaderMap, source: write_auth::Credential) -> Option<Self> {
        match source {
            write_auth::Credential::Pat => write_auth::bearer_token(headers)
                .map(|token| Self::Personal(Zeroizing::new(token.to_vec()))),
            write_auth::Credential::Session => write_auth::session_token(headers)
                .map(|token| Self::Session(Zeroizing::new(token.into()))),
        }
    }

    fn borrow(&self) -> AccountCredential<'_> {
        match self {
            Self::Personal(token) => AccountCredential::PersonalToken(token),
            Self::Session(token) => AccountCredential::BrowserSession(token),
        }
    }
}

pub(super) struct ImportContext {
    actor: Identity,
    credential: Credential,
    ip: String,
    user_agent: String,
    shutdown: CancellationToken,
}

impl ImportContext {
    pub(super) async fn authorize(
        state: &RepositoryState,
        request: Request,
    ) -> Result<(Self, Request), Response> {
        let headers = request.headers().clone();
        let (actor, source) = identify(state, &headers).await?;
        write_auth::require_mutation(&state.store, &actor, source, &headers).await?;
        let credential = Credential::from_headers(&headers, source)
            .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))?;
        let user_agent = headers
            .get(header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .chars()
            .filter(|ch| !ch.is_control())
            .take(1024)
            .collect();
        let ip = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(peer)| peer.ip().to_canonical().to_string())
            .unwrap_or_default();
        let shutdown = request
            .extensions()
            .get::<CancellationToken>()
            .cloned()
            .unwrap_or_default();
        Ok((
            Self {
                actor,
                credential,
                ip,
                user_agent,
                shutdown,
            },
            request,
        ))
    }

    pub(super) async fn preview(
        &self,
        store: &Store,
        namespace: &str,
    ) -> Result<ImportPreview, Response> {
        store
            .preview_repository_imports(self.actor.id, self.credential.borrow(), namespace)
            .await
            .map_err(creation_error)
    }
}

pub(super) struct Source {
    pub(super) name: String,
    pub(super) url: Url,
}

pub(super) async fn enqueue(
    state: RepositoryState,
    context: ImportContext,
    destination: ImportDestination,
    sources: Vec<Source>,
    token: Option<Zeroizing<String>>,
) -> Result<Vec<ImportAdmission>, Response> {
    if sources.is_empty() {
        return Ok(Vec::new());
    }
    let tracker = state.uploads.clone().ok_or_else(import_unavailable)?;
    if context.shutdown.is_cancelled() {
        return Err(import_unavailable());
    }
    let permit = BATCH_SLOTS.try_acquire().map_err(|_| {
        api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "all repository import queues are busy",
        )
    })?;
    let entries: Vec<_> = sources
        .iter()
        .map(|source| (source.name.as_str(), source.url.as_str()))
        .collect();
    let batch = state
        .store
        .enqueue_repository_imports(
            context.actor.id,
            context.credential.borrow(),
            &destination,
            &entries,
        )
        .await
        .map_err(creation_error)?;
    let jobs: Vec<_> = batch
        .admissions
        .iter()
        .zip(sources)
        .filter_map(|(admission, source)| match admission {
            ImportAdmission::Accepted(id) => Some((*id, source)),
            _ => None,
        })
        .collect();
    if !jobs.is_empty() {
        tracker.spawn(run_batch(
            state,
            context,
            destination,
            batch.id,
            jobs,
            token,
            permit,
        ));
    }
    Ok(batch.admissions)
}

struct Work<'a> {
    state: &'a RepositoryState,
    context: &'a ImportContext,
    destination: &'a ImportDestination,
    batch: &'a str,
    token: Option<&'a str>,
    stop: CancellationToken,
}

async fn run_batch(
    state: RepositoryState,
    context: ImportContext,
    destination: ImportDestination,
    batch: String,
    jobs: Vec<(i64, Source)>,
    token: Option<Zeroizing<String>>,
    _permit: SemaphorePermit<'static>,
) {
    let work = Work {
        state: &state,
        context: &context,
        destination: &destination,
        batch: &batch,
        token: token.as_deref().map(String::as_str),
        stop: context.shutdown.child_token(),
    };
    let jobs = stream::iter(jobs)
        .take_while(|_| std::future::ready(!work.stop.is_cancelled()))
        .map(|(id, source)| work.run_job(id, source))
        .buffer_unordered(CONCURRENT_CLONES);
    pin_mut!(jobs);
    let done = CancellationToken::new();
    let process = async {
        while jobs.next().await.is_some() {}
        done.cancel();
    };
    let heartbeat = async {
        let mut tick = tokio::time::interval(RENEWAL_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                _ = done.cancelled() => break,
                _ = work.stop.cancelled() => break,
                _ = tick.tick() => (),
            }
            tokio::select! {
                biased;
                _ = done.cancelled() => break,
                _ = work.stop.cancelled() => break,
                renewed = state.store.renew_repository_import_batch(&batch) => {
                    match renewed {
                        Ok(true) => {}
                        Ok(false) => work.stop.cancel(),
                        Err(error) => eprintln!("could not renew repository import batch: {error:#}"),
                    }
                }
            }
        }
    };
    // A publication holds a shared lease lock until its SQL transaction commits.
    // Keep polling the publisher while renewal waits on that lock.
    tokio::join!(process, heartbeat);
    if let Err(error) = state.store.close_repository_import_batch(&batch).await {
        eprintln!("could not close repository import batch: {error:#}");
    }
}

impl Work<'_> {
    async fn run_job(&self, id: i64, source: Source) {
        let _slot = tokio::select! {
            biased;
            _ = self.stop.cancelled() => return,
            slot = IMPORT_SLOTS.acquire() => match slot { Ok(slot) => slot, Err(_) => return },
        };
        match self
            .state
            .store
            .claim_repository_import(
                self.batch,
                id,
                self.context.actor.id,
                self.context.credential.borrow(),
                self.destination,
            )
            .await
        {
            Ok(true) => {}
            Ok(false) => return,
            Err(
                RepositoryCreationError::Unauthorized
                | RepositoryCreationError::InvalidNamespace
                | RepositoryCreationError::OrganizationAccess
                | RepositoryCreationError::OrganizationCreationDisabled
                | RepositoryCreationError::Maintenance,
            ) => {
                self.stop.cancel();
                return;
            }
            Err(error) => {
                eprintln!("could not claim repository import {id}: {error:?}");
                return;
            }
        }
        if let Err(reason) = self.clone_and_publish(id, source).await
            && let Err(error) = self
                .state
                .store
                .fail_repository_import(id, self.context.actor.id, reason)
                .await
        {
            eprintln!("could not record failed repository import {id}: {error:#}");
        }
    }

    async fn clone_and_publish(&self, id: i64, source: Source) -> Result<(), &'static str> {
        let layout = self.state.new_repository_layout;
        let clone = async {
            let staged = StagedRepository::prepare(
                self.state.repositories(),
                &self.destination.namespace,
                &source.name,
                layout,
            )
            .await
            .map_err(|_| "cannot prepare repository storage")?;
            let meta = transport::clone(&source.url, self.token, staged.path()).await
                .map_err(|_| "could not clone the source with Git smart HTTP; check the URL and access token")?;
            let prepared = staged
                .finish()
                .await
                .map_err(|_| "could not validate the imported Git directory")?;
            Ok::<_, &'static str>((prepared, meta))
        };
        let (prepared, meta) = tokio::select! {
            biased;
            _ = self.stop.cancelled() => return Err("repository import interrupted"),
            result = tokio::time::timeout(IMPORT_TIMEOUT, clone) => {
                result.map_err(|_| "repository import timed out")??
            }
        };
        let wait_for_publication = async {
            loop {
                if let Some(lock) = prepared.try_lock_publication().map_err(|error| {
                    eprintln!("could not lock publication for repository import {id}: {error:#}");
                    "cannot lock repository storage"
                })? {
                    return Ok::<_, &'static str>(lock);
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        };
        let publication_lock = tokio::select! {
            biased;
            _ = self.stop.cancelled() => return Err("repository import interrupted"),
            result = tokio::time::timeout(PUBLICATION_WAIT, wait_for_publication) => {
                result.map_err(|_| "timed out waiting for repository backup to finish")??
            }
        };
        let description = format!("Imported from {}", source.url);
        let mut pending = self
            .state
            .store
            .begin_imported_repository(
                self.context.actor.id,
                self.context.credential.borrow(),
                ImportedRepository {
                    batch: self.batch,
                    id,
                    destination: self.destination,
                    name: &source.name,
                    description: &description,
                    default_branch: &meta.default_branch,
                    request: LoginContext {
                        ip: &self.context.ip,
                        user_agent: &self.context.user_agent,
                    },
                },
                layout == forged_git::RepositoryLayout::Id,
            )
            .await
            .map_err(|error| match error {
                RepositoryCreationError::NameTaken => "destination repository already exists",
                RepositoryCreationError::Unauthorized
                | RepositoryCreationError::InvalidNamespace
                | RepositoryCreationError::OrganizationAccess
                | RepositoryCreationError::OrganizationCreationDisabled => {
                    "destination access changed during the import"
                }
                RepositoryCreationError::Maintenance => {
                    "repository import stopped by maintenance mode"
                }
                _ => "could not reserve the imported repository",
            })?;
        let repository_id = pending.repository().id;
        let bytes = prepared
            .size_bytes(repository_id)
            .map_err(|_| "could not measure imported repository storage")?;
        if !pending
            .admit_git_storage(bytes)
            .await
            .map_err(|_| "could not check the repository storage quota")?
        {
            return Err("the destination storage quota would be exceeded");
        }
        pending
            .record_import(id, self.context.actor.id, meta.branch_count)
            .await
            .map_err(|_| "could not record the imported repository")?;
        let publication = prepared
            .publish(repository_id, publication_lock)
            .await
            .map_err(|error| match error {
                RepositoryProvisionError::ExistingDirectory => {
                    "destination repository directory already exists"
                }
                RepositoryProvisionError::Unavailable(_) => {
                    "could not publish the imported repository"
                }
            })?;
        crate::repository_storage::commit_publication(pending, publication)
            .await
            .map_err(|_| "could not commit the imported repository")?;
        Ok(())
    }
}

pub(crate) async fn recover_batch_leases(store: Store, stop: CancellationToken) {
    let mut tick = tokio::time::interval(RENEWAL_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            _ = tick.tick() => {
                if let Err(error) = store.recover_expired_repository_imports().await {
                    eprintln!("could not recover abandoned repository imports: {error:#}");
                }
            }
        }
    }
}
