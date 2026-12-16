use std::env;
use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use aho_corasick::{AhoCorasick, AhoCorasickBuilder, MatchKind};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{StreamExt, stream::FuturesUnordered};
use reqwest::Response;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;

use crate::cache::{Cache, Pod};
use crate::client::{Client, Job, LogLine, Values, claim_expired, lease_lost};
use crate::docker::DockerExecutor;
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
    Shell,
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
                Executor::Docker(docker) => docker
                    .cleanup(&state.owner)
                    .await
                    .context("recover runner Docker resources")?,
                Executor::Kubernetes(kube) => kube
                    .recover(&state.owner)
                    .await
                    .context("recover runner Kubernetes Pods")?,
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
        let mut jobs = FuturesUnordered::new();
        let mut result = Ok(());
        while !shutdown.is_cancelled() {
            if jobs.len() == concurrency {
                jobs.next().await;
                continue;
            }
            // Finish each claim even if a running job completes during its HTTP request.
            let claim = timeout(Duration::from_secs(30), self.client.claim(service_level));
            tokio::pin!(claim);
            let claimed = loop {
                tokio::select! {
                    _ = active.cancelled() => break Ok(None),
                    _ = jobs.next(), if !jobs.is_empty() => {},
                    response = &mut claim => break response.context("runner claim timed out").and_then(|r| r),
                }
            };
            match claimed {
                Ok(Some(job)) if once => return self.run_claim(active, state, &job).await,
                Ok(Some(job)) => {
                    jobs.push(async move {
                        if let Err(error) = self.run_claim(active, state, &job).await {
                            eprintln!("runner job {} report failed: {error:#}", job.id);
                        }
                    });
                    continue;
                }
                Err(error) if once || lease_lost(&error) => {
                    result = Err(error);
                    break;
                }
                Err(error) => eprintln!("runner claim failed: {error:#}"),
                Ok(None) => {}
            }
            if once {
                break;
            }
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = jobs.next(), if !jobs.is_empty() => {},
                _ = sleep(Duration::from_secs(2)) => {}
            }
        }
        while jobs.next().await.is_some() {}
        result
    }

    async fn run_claim(&self, active: &CancellationToken, state: &State, job: &Job) -> Result<()> {
        let directory = state
            .job_directory()
            .and_then(|dir| Ok((dir, crate::random_hex()?)));
        let (result, canceled, cleaned) = match &directory {
            Ok((directory, scope)) => tokio::select! {
                biased;
                _ = active.cancelled() => (Err(anyhow::anyhow!("runner shutdown canceled the job")), true, false),
                error = self.maintain_lease(job) => (Err(error), true, false),
                result = async {
                    let result = self.execute((&state.owner, scope), directory, job).await;
                    let cleanup = self.cleanup_claim(&state.owner, scope, job).await;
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
            self.cleanup_claim(&state.owner, scope, job).await?;
            if result.as_ref().is_err_and(claim_expired) {
                // A revoked lease cannot accept another terminal status.
                return Ok(());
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
                Ok(()) => {
                    if let Some((cache, redactor)) = cache {
                        tokio::select! {
                            _ = active.cancelled() => {}
                            _ = timeout(Duration::from_secs(55), cache.save(&self.client, job, &redactor)) => {}
                        }
                    }
                    return Ok(());
                }
                Err(error) if claim_expired(&error) => return Ok(()),
                Err(error) if lease_lost(&error) => return Err(error),
                Err(error) => last_error = Some(error),
            }
            sleep(Duration::from_secs(attempt)).await;
        }
        Err(last_error.expect("at least one status report was attempted"))
    }

    async fn cleanup_claim(&self, owner: &str, scope: &str, job: &Job) -> Result<()> {
        let result = match &self.executor {
            Executor::Docker(docker) => docker.cleanup_claim(scope).await,
            Executor::Kubernetes(kube) => kube.cleanup(owner, Some(scope)).await,
            Executor::Shell => Ok(()),
        };
        if let Err(error) = result {
            let redactor = Redactor::new(&job.token, &Values::new());
            eprintln!(
                "runner cleanup failed for job {}: {}",
                job.id,
                redactor.mask(&format!("{error:#}")),
            );
            if matches!(self.executor, Executor::Kubernetes(_)) {
                bail!("Kubernetes Pod cleanup failed");
            }
        }
        Ok(())
    }

    async fn maintain_lease(&self, job: &Job) -> anyhow::Error {
        let mut last_renewal = Instant::now();
        loop {
            sleep(Duration::from_secs(15)).await;
            let renewal = timeout(
                Duration::from_secs(8),
                self.client.status(job, "running", 0),
            )
            .await
            .context("runner lease renewal timed out")
            .and_then(|result| result);
            match renewal {
                Ok(()) => last_renewal = Instant::now(),
                Err(error)
                    if lease_lost(&error) || last_renewal.elapsed() > Duration::from_secs(40) =>
                {
                    return error.context("job lease could not be renewed");
                }
                Err(_) => {}
            }
        }
    }

    async fn execute(
        &self,
        owner: (&str, &str),
        directory: &JobDirectory,
        job: &Job,
    ) -> Result<(i32, Option<(Cache, Redactor)>)> {
        let container = !matches!(&self.executor, Executor::Shell);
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

        let prepare = async {
            self.checkout(&workspace, job).await?;
            let alternate = if job.trigger == "merge_queue" {
                Some(
                    self.client
                        .workflow(job)
                        .await
                        .context("load merge queue workflow")?,
                )
            } else {
                None
            };
            let plan = workflow::load(&workspace, job, alternate.as_deref())?;
            match &self.executor {
                Executor::Docker(docker) => docker.policy.check_job(job, &plan)?,
                Executor::Kubernetes(kube) => kube.check_job(job, &plan)?,
                Executor::Shell => {}
            }
            let secrets = self
                .client
                .variables(job)
                .await
                .context("load job variables")?;
            Ok::<_, anyhow::Error>((plan, secrets))
        };
        let (plan, secrets) = timeout(Duration::from_secs(600), prepare)
            .await
            .context("job preparation timed out")??;

        let redactor = Redactor::new(&job.token, &secrets);
        let mut logger = JobLogger::new(&self.client, job, &redactor);
        let mut cache = Cache::new(&workspace, job, &plan.steps, container);
        let result = timeout(plan.timeout, async {
            match &self.executor {
                Executor::Kubernetes(kube) => {
                    let deadline = Instant::now() + plan.timeout;
                    let pod = kube
                        .prepare(owner, &workspace, job, &plan, &mut logger)
                        .await?;
                    let code = self
                        .run_steps(
                            StepTarget::Kubernetes(kube, &pod),
                            job,
                            &plan,
                            &secrets,
                            &mut logger,
                            &mut cache,
                        )
                        .await?;
                    if code == 0
                        && let Some(cache) = &mut cache
                    {
                        let budget = deadline
                            .saturating_duration_since(Instant::now())
                            .saturating_sub(Duration::from_secs(12));
                        if let Err(error) = cache.capture(Pod(kube, &pod), budget).await {
                            eprintln!(
                                "runner job {}: {}",
                                job.id,
                                redactor.mask(&format!("Kubernetes cache skipped: {error:#}"))
                            );
                        }
                    }
                    Ok(code)
                }
                Executor::Docker(docker) => {
                    let container = docker
                        .prepare(owner, &workspace, job, &plan, &secrets, cache.as_ref())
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
                        crate::signing::publish(&self.client, job, &workspace, &plan.steps).await?;
                    }
                    Ok(code)
                }
                Executor::Shell => {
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
                    result
                }
            }
        })
        .await
        .context("job execution timed out")?;
        let code = match result {
            Ok(code) => code,
            Err(error) if lease_lost(&error) => return Err(error),
            Err(error) => bail!("{}", redactor.mask(&format!("{error:#}"))),
        };
        Ok((code, cache.map(|cache| (cache, redactor))))
    }

    async fn checkout(&self, dir: &Path, job: &Job) -> Result<()> {
        ensure!(
            matches!(job.commit_sha.len(), 40 | 64)
                && job.commit_sha.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "job commit is not a valid Git revision"
        );
        let init = if job.commit_sha.len() == 64 {
            &["init", "-q", "--object-format=sha256"][..]
        } else {
            &["init", "-q"][..]
        };
        git(dir, init, None).await?;
        let source = self.client.source(job).await.context("load job source")?;
        git(dir, &["index-pack", "--stdin", "--strict"], Some(source)).await?;
        git(
            dir,
            &["checkout", "--quiet", "--detach", &job.commit_sha],
            None,
        )
        .await
    }
}

async fn git(dir: &Path, args: &[&str], source: Option<Response>) -> Result<()> {
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir.parent().context("checkout has no parent")?)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(if source.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .with_context(|| format!("start git {}", args[0]))?;
    let input = child.stdin.take();
    let write = async {
        if let (Some(mut response), Some(mut input)) = (source, input) {
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(reqwest::Error::without_url)?
            {
                input.write_all(&chunk).await?;
            }
            input.shutdown().await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let (output, written) = tokio::join!(child.wait_with_output(), write);
    let output = output?;
    ensure!(
        output.status.success(),
        "git {}: {}: {}",
        args[0],
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    written.context("stream Git source pack")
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
