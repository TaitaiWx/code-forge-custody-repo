use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::time::Duration;

use aho_corasick::{AhoCorasick, AhoCorasickBuilder, MatchKind};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{
    StreamExt, TryStreamExt,
    stream::{self, FuturesUnordered},
};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;

use crate::cache::{Cache, Pod};
use crate::client::{Client, Job, LogLine, Values, claim_expired, lease_lost};
use crate::docker::{DockerClaim, DockerExecutor};
use crate::kubernetes::KubernetesExecutor;
use crate::shell::ShellJob;
use crate::state::{JobDirectory, State};
use crate::steps::StepTarget;
use crate::{ServiceLevel, workflow};

pub struct Worker {
    pub client: Client,
    pub work_dir: PathBuf,
    pub executor: Executor,
    pub job_api_url: String,
    pub shutdown_grace: Duration,
}

pub enum Executor {
    Docker(DockerExecutor),
    Kubernetes(KubernetesExecutor),
    Platform(Box<crate::platform::Platform>),
    Shell,
}

struct CacheWrite {
    job: Job,
    cache: Cache,
    redactor: Redactor,
    directory: JobDirectory,
    deadline: Instant,
}

impl CacheWrite {
    async fn save(self, client: &Client, active: &CancellationToken) -> JobDirectory {
        tokio::select! {
            biased;
            _ = active.cancelled() => {}
            _ = tokio::time::sleep_until(self.deadline) => {
                eprintln!("runner job {}: cache save deadline exceeded", self.job.id);
            }
            _ = self.cache.save(client, &self.job, &self.redactor) => {}
        }
        self.directory
    }
}

async fn enqueue_cleanup(
    cleanup: &mpsc::Sender<JobDirectory>,
    directory: JobDirectory,
) -> Result<()> {
    cleanup
        .send(directory)
        .await
        .map_err(|_| anyhow::anyhow!("workspace cleanup unavailable"))
}

struct ClaimWindow {
    capacity: usize,
    parallel: usize,
}

impl ClaimWindow {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            parallel: 1,
        }
    }

    fn available(&self, running: usize, pending: usize) -> usize {
        self.capacity
            .saturating_sub(running)
            .min(self.parallel)
            .saturating_sub(pending)
    }

    fn observe(&mut self, claimed: bool) {
        self.parallel = if claimed {
            (self.parallel + 1).min(4)
        } else {
            1
        };
    }
}

#[test]
fn claims_reserve_capacity_and_back_off_when_idle() {
    let mut window = ClaimWindow::new(8);
    assert_eq!(window.available(0, 0), 1);
    window.observe(true);
    assert_eq!(window.available(1, 0), 2);
    for _ in 0..8 {
        window.observe(true);
    }
    assert_eq!(window.available(2, 0), 4);
    assert_eq!(window.available(5, 2), 1);
    assert_eq!(window.available(5, 3), 0);
    window.observe(false);
    assert_eq!(window.available(4, 2), 0);
    assert_eq!(window.available(4, 0), 1);
    assert_eq!(window.available(8, 0), 0);
}

impl Worker {
    pub async fn run(
        &self,
        shutdown: &CancellationToken,
        once: bool,
        concurrency: usize,
    ) -> Result<()> {
        let initialize = async {
            let service_level = if let Executor::Docker(docker) = &self.executor {
                timeout(Duration::from_secs(15), docker.check_docker())
                    .await
                    .context("Docker check timed out")??
            } else {
                ServiceLevel::Basic
            };
            let state = State::open(&self.work_dir, &self.client.state_key())
                .context("open runner state")?;
            match &self.executor {
                Executor::Docker(docker) => {
                    docker
                        .cleanup(&state.owner)
                        .await
                        .context("recover runner Docker resources")?;
                    docker
                        .preload()
                        .await
                        .context("preload configured Docker images")?;
                }
                Executor::Kubernetes(kube) => kube
                    .recover(&state.owner)
                    .await
                    .context("recover runner Kubernetes Pods")?,
                Executor::Platform(platform) => {
                    ensure!(
                        concurrency == 1 || !platform.serial(),
                        "dedicated host and macOS executors require concurrency 1"
                    );
                    platform.recover(&state.owner).await?;
                }
                Executor::Shell => {}
            }
            state.recover_workspaces()?;
            Ok::<_, anyhow::Error>((state, service_level))
        };
        let (state, service_level) = tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            result = initialize => result?,
        };

        let active = if self.shutdown_grace.is_zero() {
            shutdown.clone()
        } else {
            CancellationToken::new()
        };
        let timer = if self.shutdown_grace.is_zero() {
            None
        } else {
            let shutdown = shutdown.clone();
            let active = active.clone();
            let grace = self.shutdown_grace;
            Some(tokio::spawn(async move {
                shutdown.cancelled().await;
                sleep(grace).await;
                active.cancel();
            }))
        };
        let result = self
            .poll(shutdown, &active, &state, service_level, once, concurrency)
            .await;
        if let Some(timer) = timer {
            timer.abort();
        }
        if let Executor::Docker(docker) = &self.executor {
            docker
                .cleanup(&state.owner)
                .await
                .context("release runner Docker resources")?;
        }
        result
    }

    async fn poll(
        &self,
        shutdown: &CancellationToken,
        active: &CancellationToken,
        state: &State,
        service_level: ServiceLevel,
        once: bool,
        concurrency: usize,
    ) -> Result<()> {
        let (local, group) = match &self.executor {
            Executor::Docker(docker) if concurrency > 1 => {
                let group = docker.limits.slice.as_ref().map(|s| s.path.clone());
                (
                    group.is_some() || docker.local_socket().await.is_some(),
                    group,
                )
            }
            Executor::Platform(p) if p.isolated() => (true, None),
            _ => (false, None),
        };
        let target = match &self.executor {
            Executor::Platform(p) => Some(p.as_ref()),
            _ => None,
        };
        let budget = match target {
            Some(platform) => platform.budget(&self.work_dir)?,
            None => None,
        };
        let concurrency = budget
            .as_ref()
            .map_or(concurrency, |pool| pool.capacity(concurrency));
        let resources = crate::resources::Admission::new(concurrency, local, &state.owner, group)?;
        let changes = stream::unfold(
            (resources, concurrency),
            |(mut resources, mut limit)| async move {
                while resources.enabled() {
                    resources.tick().await;
                    if let Some((next, reason)) = resources.sample(limit).await {
                        limit = next;
                        return Some(((limit, reason), (resources, limit)));
                    }
                }
                None
            },
        )
        .fuse();
        let background = concurrency.clamp(1, 2);
        let (cleanup, directories) = mpsc::channel::<JobDirectory>(concurrency.max(1));
        let (writes, pending) = mpsc::channel::<CacheWrite>(concurrency.max(1));
        let saved = cleanup.clone();
        let save_caches = async move {
            stream::unfold(pending, |mut queue| async move {
                queue.recv().await.map(|write| (write, queue))
            })
            .map(Ok::<_, anyhow::Error>)
            .try_for_each_concurrent(background, |write| async {
                enqueue_cleanup(&saved, write.save(&self.client, active).await).await
            })
            .await
        };
        let cleanup_workspaces = stream::unfold(directories, |mut queue| async move {
            queue.recv().await.map(|dir| (dir, queue))
        })
        .map(Ok::<_, anyhow::Error>)
        .try_for_each_concurrent(background, |directory| async move {
            tokio::task::spawn_blocking(move || drop(directory)).await?;
            Ok(())
        });
        let poll = async move {
            tokio::pin!(changes);
            let mut jobs = FuturesUnordered::new();
            let mut claims = FuturesUnordered::new();
            let mut window = ClaimWindow::new(concurrency);
            let mut result = Ok(());
            let mut retry = Instant::now();
            let mut heartbeat = Instant::now();
            loop {
                let accepting = result.is_ok() && !shutdown.is_cancelled();
                if accepting && Instant::now() >= retry {
                    for _ in 0..window.available(jobs.len(), claims.len()) {
                        let budget = budget.as_ref();
                        let report = budget.is_some() && heartbeat <= Instant::now();
                        if report {
                            heartbeat = Instant::now() + Duration::from_secs(30);
                        }
                        claims.push(async move {
                            let permit = if let Some(pool) = budget {
                                let Some(permit) = pool.reserve().await? else {
                                    if report {
                                        timeout(Duration::from_secs(8), self.client.heartbeat())
                                            .await
                                            .context("runner heartbeat timed out")??;
                                    }
                                    return Ok((None, false, None));
                                };
                                Some(permit)
                            } else {
                                None
                            };
                            let (job, waited) = timeout(
                                Duration::from_secs(30),
                                self.client
                                    .claim(service_level, !once && budget.is_none(), target),
                            )
                            .await
                            .context("runner claim timed out")??;
                            Ok::<_, anyhow::Error>((job, waited, permit))
                        });
                    }
                }
                if !accepting && claims.is_empty() {
                    break;
                }
                let claimed = tokio::select! {
                    _ = shutdown.cancelled(), if accepting => continue,
                    _ = jobs.next(), if !jobs.is_empty() => continue,
                    Some((limit,reason))=changes.next(), if accepting => {
                        forged_concurrency::CiTiming::capture().record(reason,limit as i64);
                        eprintln!("Runner execution capacity {} -> {limit} (maximum {concurrency}, {reason})",window.capacity);
                        window.capacity=limit;
                        continue;
                    }
                    _ = tokio::time::sleep_until(retry), if accepting && claims.is_empty() && jobs.len() < window.capacity => continue,
                    Some(response) = claims.next(), if !claims.is_empty() => response,
                };
                if matches!(claimed, Ok((Some(_), ..))) {
                    retry = Instant::now();
                    window.observe(true);
                } else if claims.is_empty() {
                    window.observe(false);
                }
                match claimed {
                    Ok((Some(job), _, _permit)) if once => {
                        return self.run_claim(active, state, job, &cleanup, &writes).await;
                    }
                    Ok((Some(job), _, permit)) => {
                        let cleanup = &cleanup;
                        let writes = &writes;
                        jobs.push(async move {
                            let _permit = permit;
                            let id = job.id;
                            if let Err(error) =
                                self.run_claim(active, state, job, cleanup, writes).await
                            {
                                eprintln!("runner job {id} report failed: {error:#}");
                            }
                        });
                        continue;
                    }
                    Err(error) if once || lease_lost(&error) => {
                        result = Err(error);
                        continue;
                    }
                    Err(error) => eprintln!("runner claim failed: {error:#}"),
                    Ok((None, ..)) if once => break,
                    Ok((None, true, _)) => continue,
                    Ok((None, false, _)) => {}
                }
                retry = Instant::now() + Duration::from_secs(2);
            }
            while jobs.next().await.is_some() {}
            result
        };
        let (result, saved, cleaned) = tokio::join!(poll, save_caches, cleanup_workspaces);
        cleaned?;
        saved?;
        result
    }

    async fn run_claim(
        &self,
        active: &CancellationToken,
        state: &State,
        job: Job,
        cleanup: &mpsc::Sender<JobDirectory>,
        writes: &mpsc::Sender<CacheWrite>,
    ) -> Result<()> {
        let directory = crate::random_hex()
            .context("create job scope")
            .and_then(|scope| state.job_directory().map(|dir| (dir, scope)));
        let result = self.process_claim(active, state, &job, &directory).await;
        let Ok((directory, _)) = directory else {
            return result.map(drop);
        };
        match result {
            Ok(Some((cache, redactor))) if cache.has_pending_writes() => {
                let write = CacheWrite {
                    job,
                    cache,
                    redactor,
                    directory,
                    deadline: Instant::now() + Duration::from_secs(55),
                };
                if let Err(error) = writes.try_send(write) {
                    let directory = error.into_inner().save(&self.client, active).await;
                    enqueue_cleanup(cleanup, directory).await?;
                }
                Ok(())
            }
            other => {
                enqueue_cleanup(cleanup, directory).await?;
                other.map(drop)
            }
        }
    }

    async fn process_claim(
        &self,
        active: &CancellationToken,
        state: &State,
        job: &Job,
        directory: &Result<(JobDirectory, String)>,
    ) -> Result<Option<(Cache, Redactor)>> {
        let mut resources = DockerClaim::default();
        let (result, canceled, cleaned) = match directory {
            Ok((directory, scope)) => tokio::select! {
                biased;
                _ = active.cancelled() => (Err(anyhow::anyhow!("runner shutdown canceled the job")), true, false),
                error = self.maintain_lease(job) => (Err(error), true, false),
                result = async {
                    let result = self.execute((state, scope), directory, job, &mut resources).await;
                    let cleanup = self.cleanup_claim(&state.owner, scope, job, &resources, result.is_ok()).await;
                    result.and_then(|outcome| cleanup.map(|()| outcome))
                } => (result, false, true),
            },
            Err(error) => (
                Err(anyhow::anyhow!("{error:#}")),
                active.is_cancelled(),
                false,
            ),
        };

        // A remote exec can survive cancellation of the local CLI.
        if !cleaned && let Ok((_, scope)) = &directory {
            self.cleanup_claim(&state.owner, scope, job, &resources, false)
                .await?;
            if result.as_ref().is_err_and(claim_expired) {
                // A revoked lease cannot accept another terminal status.
                return Ok(None);
            }
        }

        let (status, code, cache) = match result {
            Ok((0, cache)) => ("success", 0, cache),
            Ok((code, _)) => ("failure", code, None),
            Err(error) => {
                if !lease_lost(&error) {
                    let message =
                        Redactor::new(&job.token, &Values::new()).mask(&format!("{error:#}"));
                    let line = LogLine {
                        stream: "system",
                        line: limit_line(&message),
                    };
                    let _ = timeout(Duration::from_secs(6), self.client.log(job, &[line])).await;
                }
                (if canceled { "canceled" } else { "failure" }, 1, None)
            }
        };
        let mut last_error = None;
        for attempt in 1..=5 {
            match timeout(
                Duration::from_secs(6),
                self.client.status(job, status, code),
            )
            .await
            .context("runner status report timed out")
            .and_then(|result| result)
            {
                Ok(()) => return Ok(cache),
                Err(error) if claim_expired(&error) => return Ok(None),
                Err(error) if lease_lost(&error) => return Err(error),
                Err(error) => last_error = Some(error),
            }
            sleep(Duration::from_secs(attempt)).await;
        }
        Err(last_error.expect("at least one status report was attempted"))
    }

    async fn cleanup_claim(
        &self,
        owner: &str,
        scope: &str,
        job: &Job,
        resources: &DockerClaim,
        completed: bool,
    ) -> Result<()> {
        let result = match &self.executor {
            Executor::Docker(docker) => docker.cleanup_claim(scope, resources, completed).await,
            Executor::Kubernetes(kube) => kube.cleanup(owner, Some(scope)).await,
            Executor::Platform(platform) => platform.cleanup(owner, scope).await,
            Executor::Shell => Ok(()),
        };
        if let Err(error) = result {
            let redactor = Redactor::new(&job.token, &Values::new());
            eprintln!(
                "runner cleanup failed for job {}: {}",
                job.id,
                redactor.mask(&format!("{error:#}")),
            );
            bail!("job resource cleanup failed");
        }
        Ok(())
    }

    async fn maintain_lease(&self, job: &Job) -> anyhow::Error {
        let mut last_renewal = Instant::now();
        let mut next = last_renewal + Duration::from_secs(3);
        loop {
            tokio::time::sleep_until(next).await;
            let started = Instant::now();
            let renewal = timeout(
                Duration::from_secs(20)
                    .min(Duration::from_secs(40).saturating_sub(last_renewal.elapsed())),
                self.client.status(job, "running", 0),
            )
            .await
            .context("runner lease renewal timed out")
            .and_then(|result| result);
            match renewal {
                Ok(()) => {
                    last_renewal = Instant::now();
                    next = started + Duration::from_secs(15);
                }
                Err(error)
                    if lease_lost(&error) || last_renewal.elapsed() > Duration::from_secs(40) =>
                {
                    return error.context("job lease could not be renewed");
                }
                Err(_) => next = Instant::now() + Duration::from_secs(3),
            }
        }
    }

    async fn execute(
        &self,
        (state, scope): (&State, &str),
        directory: &JobDirectory,
        job: &Job,
        resources: &mut DockerClaim,
    ) -> Result<(i32, Option<(Cache, Redactor)>)> {
        let owner = (state.owner.as_str(), scope);
        let container = match &self.executor {
            Executor::Platform(platform) => {
                platform.validate(job)?;
                platform.isolated()
            }
            Executor::Shell => false,
            _ => true,
        };
        ensure!(
            container || job.trigger != "merge_queue",
            "merge queue jobs cannot run in a host shell"
        );
        let directory = &directory.0;
        let workspace = directory.join("checkout");
        DirBuilder::new()
            .mode(0o755)
            .create(&workspace)
            .context("create job checkout")?;

        let start = Instant::now();
        let prepare = async {
            let checkout = async {
                let source = crate::source::checkout(
                    &workspace,
                    job,
                    &self.client,
                    container.then_some(&state.sources),
                )
                .await?;
                Ok::<_, anyhow::Error>((start.elapsed(), source))
            };
            let alternate = async {
                if job.trigger == "merge_queue" {
                    self.client
                        .workflow(job)
                        .await
                        .context("load merge queue workflow")
                        .map(Some)
                } else {
                    Ok(None)
                }
            };
            let network = async {
                if let Executor::Docker(docker) = &self.executor {
                    docker.reserve_network(owner.0, owner.1, resources).await?;
                }
                let guest = if let Executor::Platform(platform) = &self.executor
                    && !platform.local()
                {
                    Some(
                        timeout(Duration::from_secs(420), platform.prepare(owner.0, owner.1))
                            .await
                            .context("guest startup timed out")??,
                    )
                } else {
                    None
                };
                Ok::<_, anyhow::Error>((start.elapsed(), guest))
            };
            let inputs = async {
                let (checkout, alternate) = tokio::try_join!(checkout, alternate)?;
                let mut plan = workflow::load(&workspace, job, alternate.as_deref())?;
                match &self.executor {
                    Executor::Docker(docker) => docker.policy.check_job(job, &plan)?,
                    Executor::Kubernetes(kube) => kube.check_job(job, &plan)?,
                    Executor::Platform(p) => {
                        p.check_plan(&plan)?;
                        crate::actions::native_steps(&mut plan.steps, &p.os)?;
                    }
                    Executor::Shell => {}
                }
                let (secrets, ()) = tokio::try_join!(
                    async {
                        self.client
                            .variables(job)
                            .await
                            .context("load job variables")
                    },
                    crate::lfs::hydrate(&workspace, job, &self.client, plan.lfs.as_ref())
                )?;
                Ok::<_, anyhow::Error>((plan, secrets, checkout))
            };
            tokio::try_join!(inputs, network)
        };
        let ((plan, secrets, (checkout, source)), (network, guest)) =
            timeout(Duration::from_secs(600), prepare)
                .await
                .context("job preparation timed out")??;

        let prepared = start.elapsed();
        let redactor = Redactor::new(&job.token, &secrets);
        let mut logger = JobLogger::new(&self.client, job, &redactor);
        let mut cache = Cache::new(&workspace, job, &plan.steps, container);
        let result = timeout(plan.timeout, async {
            let deadline = Instant::now() + plan.timeout;
            let pod;
            let remote = match &self.executor {
                Executor::Kubernetes(kube) => {
                    pod = kube
                        .prepare(owner, &workspace, job, &plan, &mut logger)
                        .await?;
                    Pod::Kubernetes(kube, &pod)
                }
                Executor::Platform(platform) if !platform.local() => {
                    let guest = guest.as_ref().context("guest was not prepared")?;
                    logger
                        .append(
                            format!(
                                "==> {} ready in {:.1}s, transferring checkout\n",
                                platform.target,
                                network.as_secs_f32()
                            )
                            .as_bytes(),
                        )
                        .await?;
                    guest.upload(&workspace).await?;
                    Pod::Guest(guest)
                }
                Executor::Docker(docker) => {
                    let container = docker
                        .prepare(
                            (owner.0, owner.1, resources),
                            &workspace,
                            job,
                            &plan,
                            &secrets,
                            cache.as_ref(),
                        )
                        .await?;
                    let code = self
                        .run_steps(
                            StepTarget::Docker(docker, &container),
                            job,
                            &plan,
                            &secrets,
                            &mut logger,
                            &mut cache,
                        )
                        .await?;
                    if code == 0 {
                        crate::signing::publish(
                            &self.client,
                            job,
                            crate::signing::Source::Local(&workspace),
                            &plan.steps,
                        )
                        .await?;
                    }
                    return Ok(code);
                }
                Executor::Platform(_) | Executor::Shell => {
                    if !plan.services.is_empty() {
                        logger
                            .append(b"==> Service containers are skipped in host shell mode\n")
                            .await?;
                    }
                    let shell = ShellJob::start(directory, &workspace).await?;
                    let result = self
                        .run_steps(
                            StepTarget::Shell(&shell),
                            job,
                            &plan,
                            &secrets,
                            &mut logger,
                            &mut cache,
                        )
                        .await;
                    shell.finish().await?;
                    return result;
                }
            };
            let code = self
                .run_steps(
                    StepTarget::Remote(remote),
                    job,
                    &plan,
                    &secrets,
                    &mut logger,
                    &mut cache,
                )
                .await?;
            if code == 0
                && let Pod::Guest(guest) = remote
            {
                crate::signing::publish(
                    &self.client,
                    job,
                    crate::signing::Source::Guest(guest),
                    &plan.steps,
                )
                .await?;
            }
            if code == 0
                && let Some(cache) = &mut cache
            {
                let budget = deadline
                    .saturating_duration_since(Instant::now())
                    .saturating_sub(Duration::from_secs(12));
                if let Err(e) = cache.capture(remote, budget).await {
                    eprintln!(
                        "runner job {}: {}",
                        job.id,
                        redactor.mask(&format!("remote cache skipped: {e:#}"))
                    );
                }
            }
            Ok(code)
        })
        .await
        .context("job execution timed out")?;
        let code = match result {
            Ok(code) => code,
            Err(error) if lease_lost(&error) => return Err(error),
            Err(error) => bail!("{}", redactor.mask(&format!("{error:#}"))),
        };
        if std::env::var_os("FORGED_CI_TRACE_TIMINGS").is_some_and(|value| value == "1") {
            eprintln!(
                "runner timing {}",
                serde_json::json!({
                    "job_id": job.id,
                    "source": source,
                    "checkout_us": checkout.as_micros(),
                    "network_us": network.as_micros(),
                    "setup_us": (prepared - checkout).as_micros(),
                    "execute_us": (start.elapsed() - prepared).as_micros(),
                })
            );
        }
        Ok((code, cache.map(|cache| (cache, redactor))))
    }
}

pub struct Redactor(Option<AhoCorasick>);

impl Redactor {
    pub fn new(job_token: &str, secrets: &Values) -> Self {
        let parts = std::iter::once(job_token)
            .chain(secrets.values().map(String::as_str))
            .flat_map(|value| std::iter::once(value).chain(value.split(['\r', '\n'])))
            .filter(|value| !value.is_empty());
        Self(
            AhoCorasickBuilder::new()
                .match_kind(MatchKind::LeftmostLongest)
                .build(parts)
                .ok(),
        )
    }

    pub fn mask(&self, text: &str) -> String {
        let Some(patterns) = &self.0 else {
            return "***".into();
        };
        let mut output = String::with_capacity(text.len());
        let mut last = 0;
        for found in patterns.find_iter(text) {
            output.push_str(&text[last..found.start()]);
            output.push_str("***");
            last = found.end();
        }
        output.push_str(&text[last..]);
        output
    }
}

const MAX_LINE: usize = 16 << 10;
const MAX_BATCH: usize = 1 << 20;
const TRUNCATED: &str = "[line exceeds the runner log limit]";

fn limit_line(text: &str) -> String {
    if text.len() > MAX_LINE {
        TRUNCATED.into()
    } else {
        text.into()
    }
}

pub struct JobLogger<'a> {
    client: &'a Client,
    job: &'a Job,
    redactor: &'a Redactor,
    buffer: Vec<u8>,
    lines: Vec<LogLine>,
    batch_bytes: usize,
    dropped: bool,
}

impl<'a> JobLogger<'a> {
    fn new(client: &'a Client, job: &'a Job, redactor: &'a Redactor) -> Self {
        Self {
            client,
            job,
            redactor,
            buffer: Vec::new(),
            lines: Vec::new(),
            batch_bytes: 12,
            dropped: false,
        }
    }

    pub async fn append(&mut self, mut bytes: &[u8]) -> Result<()> {
        while !bytes.is_empty() {
            let newline = bytes.iter().position(|byte| *byte == b'\n');
            let end = newline.unwrap_or(bytes.len());
            if end > MAX_LINE - self.buffer.len() {
                self.dropped = true;
            } else if !self.dropped {
                self.buffer.extend_from_slice(&bytes[..end]);
            }
            if newline.is_some() {
                self.queue_line().await?;
                bytes = &bytes[end + 1..];
            } else {
                break;
            }
        }
        Ok(())
    }

    async fn queue_line(&mut self) -> Result<()> {
        let line = if self.dropped {
            TRUNCATED.into()
        } else {
            let bytes = self.buffer.strip_suffix(b"\r").unwrap_or(&self.buffer);
            limit_line(&self.redactor.mask(&String::from_utf8_lossy(bytes)))
        };
        self.buffer.clear();
        self.dropped = false;
        let line = LogLine {
            stream: "stdout",
            line,
        };
        let length = serde_json::to_vec(&line)?.len() + 1;
        if self.lines.len() >= 32 || self.batch_bytes + length > MAX_BATCH {
            self.flush().await?;
        }
        self.lines.push(line);
        self.batch_bytes += length;
        if self.lines.len() >= 32 {
            self.flush().await?;
        }
        Ok(())
    }

    pub(super) async fn flush(&mut self) -> Result<()> {
        if !self.lines.is_empty() {
            timeout(
                Duration::from_secs(10),
                self.client.log(self.job, &self.lines),
            )
            .await
            .context("stream job log timed out")?
            .context("stream job log")?;
            self.lines.clear();
            self.batch_bytes = 12;
        }
        Ok(())
    }

    pub async fn end_step(&mut self) -> Result<()> {
        if !self.buffer.is_empty() || self.dropped {
            self.queue_line().await?;
        }
        self.flush().await
    }
}
