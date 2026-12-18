use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use axum::{
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use forged_git::{ReadRepository, RepositoryLayout};
use forged_store::{Identity, ReadableRepository, Store};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

use super::{authentication::Authentication, public_urls, repository_error};
use crate::{
    Config,
    git_access::{self, AccessError},
    git_receive::ReceiveSettings,
};

#[derive(Clone)]
pub(crate) struct RepositoryState {
    pub(super) store: Store,
    pub(super) authentication: Authentication,
    root: Arc<PathBuf>,
    pub(super) pr_plans: Arc<Semaphore>,
    pub(super) pr_allocations: Arc<forged_concurrency::Batches<i64, Mutex<()>>>,
    pub(super) publications: Arc<forged_concurrency::Batches<(i64, String), Mutex<()>>>,
    pub(super) pack_spool: Arc<Semaphore>,
    pub(super) lfs_downloads: Option<tokio::sync::mpsc::Sender<i64>>,
    pub(super) lfs_writes: Arc<forged_concurrency::Batches<String, Mutex<bool>>>,
    pub(super) lfs_resume_mib: usize,
    pub(super) lfs_spool: Arc<Semaphore>,
    pub(super) uploads_in_flight: Arc<super::transport::Uploads>,
    pub(super) new_repository_layout: RepositoryLayout,
    pub(super) data_dir: Arc<PathBuf>,
    pub(crate) pages_domains: Arc<std::collections::BTreeMap<String, i64>>,
    pub(super) public_url: Arc<str>,
    pub(super) s3: Option<forged_objectstore::S3>,
    pub(super) uploads: Option<tokio_util::task::TaskTracker>,
    pub(super) receive: Option<Arc<ReceiveSettings>>,
    pub(super) ai: Option<crate::ai::Provider>,
    pub(super) ai_auto_review_prs: bool,
    ssh_public_host: Arc<str>,
    ssh_port: Arc<str>,
}

impl RepositoryState {
    pub(crate) fn new(
        store: Store,
        config: &Config,
        s3: Option<forged_objectstore::S3>,
        uploads: Option<tokio_util::task::TaskTracker>,
        receive: Option<Arc<ReceiveSettings>>,
    ) -> Self {
        let ai = if receive.is_some() {
            crate::ai::Provider::configure(config)
                .map_err(|_| eprintln!("AI provider configuration is invalid"))
                .unwrap_or_default()
        } else {
            None
        };
        Self {
            lfs_downloads: uploads
                .as_ref()
                .map(|tasks| super::lfs::track_downloads(store.clone(), tasks)),
            authentication: Authentication::new(store.clone()),
            store,
            root: Arc::new(config.repos_dir()),
            pr_plans: Arc::new(Semaphore::new(config.pr_plan_concurrency)),
            pr_allocations: Arc::default(),
            publications: Arc::default(),
            pack_spool: Arc::new(Semaphore::new(config.git_spool_mib)),
            lfs_writes: Arc::default(),
            lfs_resume_mib: config.lfs_spool_mib,
            lfs_spool: Arc::new(Semaphore::new(config.lfs_spool_mib)),
            uploads_in_flight: Arc::default(),
            new_repository_layout: RepositoryLayout::Slug,
            data_dir: Arc::new(config.data_dir.clone()),
            pages_domains: Default::default(),
            public_url: Arc::from(config.public_url.as_str()),
            s3,
            uploads,
            receive,
            ai,
            ai_auto_review_prs: config.ai_auto_review_prs,
            ssh_public_host: Arc::from(config.ssh_public_host.as_str()),
            ssh_port: Arc::from(
                config
                    .ssh_addr
                    .rsplit_once(':')
                    .map_or("2222", |(_, port)| port),
            ),
        }
    }

    pub(super) fn repositories(&self) -> &Path {
        &self.root
    }

    pub(super) fn clone_addresses(
        &self,
        repo: &ReadableRepository,
        uri: &Uri,
        headers: &HeaderMap,
    ) -> Option<(url::Url, String, String)> {
        let http = public_urls::public_base(&self.public_url, uri, headers)?;
        let ssh = public_urls::ssh_base(&self.ssh_public_host, &self.ssh_port, &http);
        let (ssh, authority) = ssh.map_or_else(
            || (String::new(), String::new()),
            |ssh| {
                use url::Position;
                let authority = ssh[Position::BeforeHost..Position::AfterPort].to_owned();
                (
                    public_urls::repository_url(ssh, repo).to_string(),
                    authority,
                )
            },
        );
        Some((public_urls::repository_url(http, repo), ssh, authority))
    }

    pub(super) async fn authorize(
        &self,
        headers: &HeaderMap,
        namespace: &str,
        name: &str,
        git: bool,
    ) -> Result<(ReadableRepository, Option<Identity>), Response> {
        let actor = self
            .authentication
            .identify(headers, git)
            .await
            .map_err(IntoResponse::into_response)?;
        self.lookup(
            namespace,
            name,
            actor.as_ref().map(|identity| identity.id),
            git,
        )
        .await
        .map(|repository| (repository, actor))
    }

    pub(super) async fn lookup(
        &self,
        namespace: &str,
        name: &str,
        actor: Option<i64>,
        git: bool,
    ) -> Result<ReadableRepository, Response> {
        git_access::lookup(&self.store, namespace, name, actor)
            .await
            .map_err(|error| access_error(error, git))
    }

    pub(super) async fn authorize_git_read(
        &self,
        headers: &HeaderMap,
        namespace: &str,
        name: &str,
    ) -> Result<(ReadableRepository, Option<Identity>), Response> {
        let (actor, restriction) = self
            .authentication
            .identify_scoped(headers, true)
            .await
            .map_err(IntoResponse::into_response)?
            .unzip();
        let mut repo = self
            .lookup(namespace, name, actor.as_ref().map(|a| a.id), true)
            .await?;
        if let Some(id) = restriction.flatten() {
            if repo.id != id {
                return Err(access_error(AccessError::NotFound, true));
            }
            repo.can_write = false;
        }
        Ok((repo, actor))
    }

    pub(super) async fn open_git(
        &self,
        headers: &HeaderMap,
        namespace: &str,
        name: &str,
    ) -> Result<(ReadableRepository, ReadRepository, Option<i64>), Response> {
        let (authorized, actor) = self.authorize_git_read(headers, namespace, name).await?;
        let actor = actor.map(|identity| identity.id);
        let (repo, git) = self.open_authorized(authorized, actor, true).await?;
        Ok((repo, git, actor))
    }

    pub(super) async fn open_browse(
        &self,
        headers: &HeaderMap,
        namespace: &str,
        name: &str,
    ) -> Result<(ReadableRepository, ReadRepository), Response> {
        let (authorized, actor) = self.authorize(headers, namespace, name, false).await?;
        self.open_authorized(authorized, actor.map(|identity| identity.id), false)
            .await
    }

    pub(super) async fn open_authorized(
        &self,
        authorized: ReadableRepository,
        actor: Option<i64>,
        git: bool,
    ) -> Result<(ReadableRepository, ReadRepository), Response> {
        git_access::open_authorized(&self.store, &self.root, authorized, actor)
            .await
            .map_err(|error| access_error(error, git))
    }
}

pub(super) fn extend_spool(reservation: &mut OwnedSemaphorePermit, end: u64) -> bool {
    let extra = end
        .div_ceil(1 << 20)
        .saturating_sub(reservation.num_permits() as u64);
    if extra == 0 {
        return true;
    }
    let Ok(extra) = u32::try_from(extra) else {
        return false;
    };
    let Ok(permit) = reservation
        .semaphore()
        .clone()
        .try_acquire_many_owned(extra)
    else {
        return false;
    };
    reservation.merge(permit);
    true
}

pub(super) fn access_error(error: AccessError, git: bool) -> Response {
    let (status, message) = match error {
        AccessError::NotFound => (StatusCode::NOT_FOUND, "repo not found"),
        AccessError::Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
        AccessError::Unauthenticated => (StatusCode::UNAUTHORIZED, "unauthorized"),
        AccessError::Moved => (StatusCode::CONFLICT, "repository moved"),
        AccessError::Unavailable(error) => {
            eprintln!("repository unavailable: {error:#}");
            (StatusCode::SERVICE_UNAVAILABLE, "repository unavailable")
        }
    };
    repository_error(status, message, git)
}
