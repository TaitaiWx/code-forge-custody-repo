use std::sync::Arc;

use crate::system_observability::{
    logs::{self, Level},
    metrics,
    telemetry::Telemetry,
};
use crate::{Access, Config, VERSION, git_receive::ReceiveSettings, health, open_store};
use anyhow::{Context, Result, ensure};
use axum::{Extension, Json, Router, extract::State, http::StatusCode, routing::get};
use forged_store::{DatabaseStatus, RunnerRouting, Store};
use serde_json::{Value, json};
use tokio::{
    net::{TcpListener, TcpSocket, lookup_host},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Infrastructure,
    Read,
    Storage,
    Git,
    Ci,
}

#[derive(Default)]
pub(crate) struct HttpControl {
    pub(crate) listener: Option<TcpListener>,
    pub(crate) shutdown: CancellationToken,
}

pub async fn serve(config: &Config, mode: Mode, enable_ssh: bool) -> Result<()> {
    serve_inner(
        config,
        mode,
        enable_ssh,
        health::DeploymentReadiness::InfrastructureOnly,
        false,
        HttpControl::default(),
    )
    .await
}

pub(crate) async fn serve_application(
    config: &Config,
    enable_ssh: bool,
    migrate: bool,
    http: HttpControl,
) -> Result<()> {
    if let Some(root) = crate::http::web_root() {
        ensure!(
            root.join("index.html")
                .metadata()
                .is_ok_and(|file| file.is_file() && file.len() > 0),
            "FORGED_WEB_DIR must contain a non-empty index.html"
        );
    }
    serve_inner(
        config,
        Mode::Ci,
        enable_ssh,
        health::DeploymentReadiness::Serving,
        migrate,
        http,
    )
    .await
}

async fn bind_http(
    address: &str,
    backlog: u32,
    _user_timeout: std::time::Duration,
) -> std::io::Result<TcpListener> {
    let mut error = std::io::ErrorKind::AddrNotAvailable.into();
    for addr in lookup_host(address).await? {
        let bind = || {
            let socket = if addr.is_ipv4() {
                TcpSocket::new_v4()?
            } else {
                TcpSocket::new_v6()?
            };
            #[cfg(not(windows))]
            socket.set_reuseaddr(true)?;
            #[cfg(target_os = "linux")]
            socket2::SockRef::from(&socket).set_tcp_user_timeout(Some(_user_timeout))?;
            socket.bind(addr)?;
            socket.listen(backlog)
        };
        match bind() {
            Ok(listener) => return Ok(listener),
            Err(e) => error = e,
        }
    }
    Err(error)
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn http_listener_releases_stalled_writers() -> std::io::Result<()> {
    use std::time::Duration;
    use tokio::io::AsyncWriteExt;

    let timeout = Duration::from_secs(1);
    let listener = bind_http("127.0.0.1:0", 16, timeout).await?;
    let client = TcpSocket::new_v4()?;
    client.set_recv_buffer_size(4096)?;
    let _reader = client.connect(listener.local_addr()?).await?;
    let (mut writer, _) = listener.accept().await?;
    let socket = socket2::SockRef::from(&writer);
    assert_eq!(socket.tcp_user_timeout()?, Some(timeout));
    socket.set_send_buffer_size(4096)?;
    let block = vec![0; 128 << 10];
    let error = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Err(error) = writer.write_all(&block).await {
                return error;
            }
        }
    })
    .await
    .expect("stalled TCP connection remained open");
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    Ok(())
}

async fn serve_inner(
    config: &Config,
    mode: Mode,
    enable_ssh: bool,
    readiness: health::DeploymentReadiness,
    migrate: bool,
    http: HttpControl,
) -> Result<()> {
    config.validate()?;
    let _pack_cache = forged_git::pack_cache::initialize()?;
    let standalone = matches!(readiness, health::DeploymentReadiness::Serving);
    let layout = config.new_repository_layout(if standalone {
        forged_git::RepositoryLayout::Id
    } else {
        forged_git::RepositoryLayout::Slug
    })?;
    let dependency_rescan = if mode == Mode::Ci {
        crate::dependency_rescan::Client::configured(&config.osv_rescan_url)?
    } else {
        None
    };
    let git_writes = matches!(mode, Mode::Git | Mode::Ci);
    let storage_writes = mode == Mode::Storage || git_writes;
    let mirror_policy = Arc::new(crate::push_mirrors::Policy::new(if git_writes {
        &config.push_mirror_origins
    } else {
        &[]
    })?);
    if migrate {
        let data = config.data_dir.clone();
        let repositories = config.repos_dir();
        tokio::task::spawn_blocking(move || {
            prepare_migration_storage(&data, git_writes.then_some(repositories.as_path()))
        })
        .await
        .context("join Forge migration storage check")??;
    }
    let access = if storage_writes {
        ensure!(
            migrate || config.uses_postgres() || config.db_path().is_file(),
            "the Forge database is missing; run schema migrate or serve --migrate",
        );
        Access::ReadWrite
    } else {
        Access::ReadOnly
    };
    let store = open_store(config, access).await?;
    if storage_writes {
        if migrate {
            store
                .migrate()
                .await
                .context("apply Forge schema migrations")?;
        }
        let schema = store.schema_status().await?;
        ensure!(
            schema.pending.is_empty() && schema.unknown.is_empty(),
            "the installed database schema must match this Forge build; inspect it with schema status",
        );
    }
    if git_writes && store.needs_setup().await? {
        config
            .ensure_dirs()
            .context("provision an uninitialized Forge data directory")?;
    }
    let receive = if git_writes {
        Some(Arc::new(ReceiveSettings::new(config).await?))
    } else {
        None
    };
    let probe_store = store.clone();
    let probes = health::router(health::HealthState::new(
        config.data_dir.clone(),
        Some(config.repos_dir().join(".forged-push-outbox")),
        receive.as_ref().map(|settings| settings.channel.clone()),
        VERSION,
        readiness,
        move || {
            let store = probe_store.clone();
            async move {
                match store.probe().await {
                    Ok(DatabaseStatus::Available) => health::DatabaseStatus::Ready,
                    Ok(DatabaseStatus::ReadOnly) => health::DatabaseStatus::ReadOnly,
                    Err(_) => health::DatabaseStatus::Unavailable,
                }
            }
        },
    ));
    let probes = if git_writes {
        probes.layer(axum::middleware::from_fn_with_state(
            crate::http::BrowserTransport::new(config),
            crate::http::bootstrap_health_csrf,
        ))
    } else {
        probes
    };
    let setup = Router::new()
        .route("/api/setup/status", get(setup_status))
        .with_state(store.clone());
    let mut app = probes.merge(setup);
    let mut pages = None;
    let uploads = tokio_util::task::TaskTracker::new();
    let mail = crate::mail_tasks::MailDelivery::configure(config, git_writes);
    let s3 = if mode == Mode::Infrastructure {
        None
    } else {
        crate::object_storage::configured_s3(config).await?
    };
    if mode != Mode::Infrastructure {
        let mut repositories = crate::http::RepositoryState::new(
            store.clone(),
            config,
            s3.clone(),
            storage_writes.then(|| uploads.clone()),
            receive.clone(),
        );
        let domains = crate::http::pages::domains(&config.public_url, &config.pages_domains)?;
        if !domains.is_empty() {
            repositories.pages_domains = Arc::new(domains);
            pages = Some(repositories.clone());
        }
        app = app.merge(crate::http::router(
            repositories,
            config,
            mode == Mode::Ci,
            mail.clone(),
            layout,
        ));
    }
    if mode == Mode::Ci {
        app = app.merge(crate::http::runner::router(
            store.clone(),
            config,
            s3.clone(),
            uploads.clone(),
        ));
    }
    if git_writes {
        app = app.layer(Extension(Arc::clone(&mirror_policy)));
    }
    let HttpControl {
        listener,
        shutdown: http_shutdown,
    } = http;
    let listener = match listener {
        Some(listener) => listener,
        None => {
            let address = config.http_bind_addr()?;
            bind_http(&address, config.http_backlog, config.http_tcp_user_timeout)
                .await
                .with_context(|| format!("listen on {address}"))?
        }
    };
    let local_ci = if mode == Mode::Ci {
        crate::local_ci::LocalCi::configure(
            config,
            store.clone(),
            s3.clone(),
            uploads.clone(),
            listener.local_addr()?,
        )
        .await?
    } else {
        None
    };
    let runner_routing = if local_ci.is_some() && config.ci_docker {
        RunnerRouting::LocalDocker
    } else if local_ci.is_some() {
        RunnerRouting::LocalShell
    } else if config.ci_require_external_runner {
        RunnerRouting::External
    } else {
        RunnerRouting::SelfHostedOnly
    };
    let local_workers = local_ci.as_ref().map_or(0, |_| config.ci_workers);
    app = app.merge(metrics::router(store.clone(), config, local_workers));
    let ssh = if enable_ssh {
        let receive = receive.as_ref().context("Git SSH requires Git writes")?;
        let server = crate::ssh::Server::bind(config, store.clone(), receive.clone()).await?;
        eprintln!(
            "forged {VERSION} Git SSH listening on {}",
            server.address()?
        );
        Some(server)
    } else {
        None
    };
    let fingerprint = ssh
        .as_ref()
        .map(|server| server.fingerprint.clone())
        .unwrap_or_default();
    app = app.merge(Router::new().route(
        "/api/setup/ssh-fingerprint",
        get(move || async move { Json(fingerprint) }),
    ));
    eprintln!(
        "forged {VERSION} {} listening on {}",
        match mode {
            Mode::Infrastructure => "infrastructure",
            Mode::Read => "repository reads",
            Mode::Storage => "repository reads and LFS storage",
            Mode::Git => "Git HTTP and LFS",
            Mode::Ci => "Git HTTP, LFS and CI",
        },
        listener.local_addr()?
    );
    logs::record(
        Level::Info,
        "Forge HTTP listener started",
        format_args!("address={}", listener.local_addr()?),
    );
    let stop_push_worker = tokio_util::sync::CancellationToken::new();
    let release_cleanup = storage_writes.then(|| {
        tokio::spawn(crate::http::recover_release_assets(
            store.clone(),
            config.release_assets_dir(),
            s3.clone(),
            stop_push_worker.clone(),
        ))
    });
    let failover_store = store.clone();
    let shutdown_store = store.clone();
    let background = if git_writes {
        let dispatcher =
            crate::webhooks::Dispatcher::new(store.clone(), config.webhook_public_only)?;
        let audit_dispatcher = crate::audit_delivery::Dispatcher::new(store.clone())?;
        let receive = receive.as_ref().context("missing Git receive settings")?;
        let root = receive.repositories().to_owned();
        let push_mirrors = mirror_policy.available();
        let mirror_data_dir = config.data_dir.clone();
        let stop = stop_push_worker.clone();
        let auto_merge =
            crate::http::run_auto_merge(store.clone(), config, receive.clone(), stop.clone());
        let advisory_source = dependency_rescan
            .as_ref()
            .map(|client| client.source().to_owned());
        let merge_queue = crate::http::run_merge_queue(
            store.clone(),
            config,
            receive.clone(),
            advisory_source,
            stop.clone(),
        );
        let notification_mail = crate::http::deliver_notification_mail(
            store.clone(),
            mail.mailer.clone(),
            stop.clone(),
        );
        let rescan_interval = config.osv_rescan_interval;
        let cache_dir = config.data_dir.clone();
        let storage_maintenance =
            crate::storage_maintenance::StorageMaintenance::new(config, root.clone(), s3.clone());
        let backup_scheduler = crate::backup::scheduler::Scheduler::configure(config)?;
        let cache_s3 = s3.clone();
        let cache_retention = config.cache_retain_days;
        let alert_data_dir = config.data_dir.clone();
        let webhook_public_only = config.webhook_public_only;
        let mut workers = JoinSet::new();
        crate::post_push::start(
            &mut workers,
            root.clone(),
            store.clone(),
            push_mirrors,
            stop.clone(),
        );
        workers.spawn(auto_merge);
        workers.spawn(crate::http::run_tag_releases(
            crate::http::RepositoryState::new(store.clone(), config, s3.clone(), None, None),
            stop.clone(),
        ));
        if mode == Mode::Ci {
            workers.spawn(merge_queue);
            workers.spawn(crate::runner_scheduler::run(
                root.clone(),
                store.clone(),
                runner_routing,
                stop.clone(),
            ));
        }
        workers.spawn(async move {
            let ci = async {
                if mode == Mode::Ci {
                    tokio::join!(
                        crate::dependency_rescan::run(
                            store.clone(),
                            dependency_rescan,
                            rescan_interval,
                            stop.clone(),
                        ),
                        crate::ci_schedule::run(root.clone(), store.clone(), stop.clone()),
                        crate::http::runner::recover_expired_leases(store.clone(), stop.clone()),
                        crate::http::runner::recover_workflow_cache(
                            store.clone(),
                            cache_dir.clone(),
                            cache_s3.clone(),
                            cache_retention,
                            stop.clone(),
                        ),
                        crate::http::runner::recover_runner_artifacts(
                            store.clone(),
                            cache_dir,
                            cache_s3,
                            stop.clone(),
                        ),
                    );
                }
            };
            tokio::join!(
                crate::push_mirrors::run(
                    root.clone(),
                    mirror_data_dir,
                    store.clone(),
                    mirror_policy,
                    stop.clone(),
                ),
                notification_mail,
                dispatcher.run(stop.clone()),
                crate::alerts::run(
                    store.clone(),
                    alert_data_dir,
                    webhook_public_only,
                    stop.clone()
                ),
                crate::secret_history::run(root.clone(), store.clone(), stop.clone()),
                audit_dispatcher.run(stop.clone()),
                crate::http::expire_browser_auth(store.clone(), stop.clone()),
                crate::http::run_usage_maintenance(store.clone(), stop.clone()),
                crate::http::recover_repository_imports(store.clone(), stop.clone()),
                crate::repository_storage::recover_publications(
                    store.clone(),
                    root.clone(),
                    stop.clone()
                ),
                async {
                    if let Some(scheduler) = backup_scheduler {
                        scheduler.run(stop.clone()).await;
                    }
                },
                storage_maintenance.run(store.clone(), stop.clone()),
                async {
                    tokio::select! {
                        _ = stop.cancelled()=>{},
                        result = forged_git::adapt_git_concurrency(|| {
                            let (limit, connected, idle) = store.database_pool_usage();
                            connected >= limit && idle == 0
                        }) => if let Err(error)=result {
                            eprintln!("Git concurrency using fixed limits: {error:#}");
                        }
                    }
                },
                ci,
            );
        });
        Some(tokio::spawn(supervise(workers, http_shutdown.clone())))
    } else {
        None
    };
    let signal = http_shutdown.clone();
    let signal_listener = tokio::spawn(async move {
        tokio::select! {
            _ = signal.cancelled() => {},
            _ = shutdown() => signal.cancel(),
        }
    });
    let database_worker = {
        let stop = http_shutdown.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = stop.cancelled() => {},
                _ = failover_store.monitor_postgres_failover() => {},
            }
        })
    };
    let ssh_worker = ssh.map(|server| {
        let stop = http_shutdown.clone();
        tokio::spawn(async move {
            let result = server.run(stop.clone()).await;
            stop.cancel();
            result
        })
    });
    let local_worker = local_ci.map(|runner| {
        let stop = http_shutdown.clone();
        tokio::spawn(async move {
            let result = runner.run(stop.clone()).await;
            stop.cancel();
            result
        })
    });
    if let Some(pages) = pages {
        app = app.layer(axum::middleware::from_fn_with_state(
            pages,
            crate::http::pages::dispatch,
        ));
    }
    let telemetry = Telemetry::configure(&config.telemetry).await;
    let mut app = app
        .layer(Extension(http_shutdown.clone()))
        .layer(axum::middleware::from_fn(logs::capture_http));
    if let Some(tracing) = &telemetry {
        app = tracing.instrument(app);
    }
    let close_http = http_shutdown.clone();
    let result = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        close_http.cancelled().await;
    })
    .await;
    http_shutdown.cancel();
    stop_push_worker.cancel();
    database_worker
        .await
        .context("join PostgreSQL failover monitor")?;
    if let Some(tracing) = telemetry {
        tracing.shutdown().await;
    }
    let local_result = match local_worker {
        Some(worker) => worker
            .await
            .context("join local CI service")
            .and_then(|result| result),
        None => Ok(()),
    };
    uploads.close();
    uploads.wait().await;
    mail.tasks.drain().await;
    if let Some(s3) = s3 {
        s3.drain_upload_aborts().await;
    }
    if let Some(worker) = background {
        worker.await.context("join Git background workers")??;
    }
    if let Some(worker) = release_cleanup {
        worker.await.context("join release asset cleanup")?;
    }
    if let Some(worker) = ssh_worker {
        worker.await.context("join Git SSH server")??;
    }
    signal_listener
        .await
        .context("join shutdown signal listener")?;
    shutdown_store.close_sqlite().await?;
    local_result?;
    Ok(result?)
}

async fn supervise(mut workers: JoinSet<()>, shutdown: CancellationToken) -> Result<()> {
    let mut failure = None;
    while let Some(result) = workers.join_next().await {
        let outcome = result
            .context("Git background worker failed")
            .and_then(|()| {
                ensure!(
                    shutdown.is_cancelled(),
                    "Git background worker exited unexpectedly"
                );
                Ok(())
            });
        if let Err(error) = outcome {
            eprintln!("{error:#}");
            shutdown.cancel();
            failure.get_or_insert(error);
        }
    }
    failure.map_or(Ok(()), Err)
}

fn prepare_migration_storage(
    data: &std::path::Path,
    repositories: Option<&std::path::Path>,
) -> Result<()> {
    const PREFIX: &str = ".forged-migration-probe-";
    let probe = |directory: &std::path::Path| {
        health::probe_directory(directory, PREFIX).with_context(|| {
            format!(
                "Forge must be able to write {} before database migration",
                directory.display()
            )
        })
    };
    std::fs::create_dir_all(data).context("create the Forge data directory")?;
    probe(data)?;
    if let Some(repositories) = repositories {
        match std::fs::metadata(repositories) {
            Ok(metadata) => {
                ensure!(metadata.is_dir(), "invalid Git repository directory");
                probe(repositories)?;
            }
            // First-time setup provisions the repository directory. An existing
            // installation with a missing Git volume must not create a replacement.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("inspect Git storage before migration"),
        }
        let journal = repositories.join(".forged-push-outbox");
        match std::fs::symlink_metadata(&journal) {
            Ok(metadata) => {
                ensure!(metadata.is_dir(), "invalid Git push journal directory");
                probe(&journal)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error).context("inspect Git push journal before migration"),
        }
    }
    Ok(())
}

async fn setup_status(State(store): State<Store>) -> (StatusCode, Json<Value>) {
    match store.needs_setup().await {
        Ok(needs_setup) => (StatusCode::OK, Json(json!({ "needs_setup": needs_setup }))),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "database unavailable" })),
        ),
    }
}

pub(crate) async fn shutdown() {
    #[cfg(unix)]
    {
        if let Ok(mut termination) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => (),
                _ = termination.recv() => (),
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::{CancellationToken, JoinSet, supervise};

    #[tokio::test]
    async fn worker_exit_stops_service_and_drains_peers() {
        let shutdown = CancellationToken::new();
        let drained = CancellationToken::new();
        let mut workers = JoinSet::new();
        let stop = shutdown.clone();
        let done = drained.clone();
        workers.spawn(async move {
            stop.cancelled().await;
            done.cancel();
        });
        workers.spawn(async {});
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            supervise(workers, shutdown.clone()),
        )
        .await
        .unwrap();
        assert!(result.is_err());
        assert!(shutdown.is_cancelled() && drained.is_cancelled());
    }

    #[tokio::test]
    async fn requested_shutdown_drains_without_error() {
        let shutdown = CancellationToken::new();
        let mut workers = JoinSet::new();
        workers.spawn(shutdown.clone().cancelled_owned());
        shutdown.cancel();
        supervise(workers, shutdown).await.unwrap();
    }
}
