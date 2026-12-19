use std::{
    io,
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    process::Stdio,
    sync::LazyLock,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use regex::Regex;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::{MissedTickBehavior, interval, timeout},
};
use tokio_util::sync::CancellationToken;

use crate::{
    actions::{is_cache, shell_quote},
    cache::{Cache, Pod},
    client::{Job, Values},
    conditions,
    docker::DockerExecutor,
    shell::ShellJob,
    worker::{JobLogger, Worker},
    workflow::{self, Plan, Step},
};

static ENV_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap());

pub(super) fn valid_env_name(key: &str) -> bool {
    ENV_NAME.is_match(key)
}

pub(super) enum StepTarget<'a> {
    Docker(&'a DockerExecutor, &'a crate::docker::DockerJob),
    Remote(Pod<'a>),
    Shell(&'a ShellJob),
}

impl StepTarget<'_> {
    fn api_url(&self, base: &str) -> String {
        match self {
            Self::Docker(..) => base
                .replacen("://127.0.0.1", "://host.docker.internal", 1)
                .replacen("://localhost", "://host.docker.internal", 1),
            Self::Remote(_) | Self::Shell(_) => base.to_owned(),
        }
    }

    fn home(&self, cache: Option<&Cache>) -> Option<String> {
        match self {
            Self::Docker(..) => cache.map(|cache| cache.container_home().to_owned()),
            Self::Remote(Pod::Kubernetes(..)) => {
                Some(cache.map_or_else(|| "/tmp".into(), Cache::pod_home))
            }
            Self::Remote(Pod::Guest(g)) => Some(g.home(cache)),
            Self::Shell(job) => Some(cache.map_or_else(
                || job.home().to_string_lossy().into_owned(),
                |cache| cache.host_home().to_string_lossy().into_owned(),
            )),
        }
    }
}

impl Worker {
    pub(super) async fn run_steps(
        &self,
        target: StepTarget<'_>,
        job: &Job,
        plan: &Plan,
        secrets: &Values,
        logger: &mut JobLogger<'_>,
        cache: &mut Option<Cache>,
    ) -> Result<i32> {
        let repo = format!("{}/{}", job.repo.owner, job.repo.name);
        let api_url = if self.job_api_url.is_empty() {
            target.api_url(&self.client.base)
        } else {
            self.job_api_url.clone()
        };
        let github = workflow::git_context(job, &repo);
        let mut env: Values = [
            ("CI", "true".into()),
            ("FORGED", "true".into()),
            ("FORGED_API_BASE", api_url.clone()),
            ("FORGED_API_URL", api_url),
            ("FORGED_REPO", repo),
            ("FORGED_COMMIT", job.commit_sha.clone()),
            ("FORGED_REF", job.git_ref.clone()),
            ("FORGED_PIPELINE_ID", job.pipeline_id.to_string()),
            ("FORGED_JOB_ID", job.id.to_string()),
            ("FORGED_JOB_TOKEN", job.token.clone()),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value))
        .collect();

        if let crate::worker::Executor::Platform(platform) = &self.executor {
            env.insert(
                "RUNNER_OS".into(),
                match platform.os.as_str() {
                    "macos" => "macOS",
                    "windows" => "Windows",
                    _ => "Linux",
                }
                .into(),
            );
            env.insert(
                "RUNNER_ARCH".into(),
                if platform.arch == "amd64" {
                    "X64"
                } else {
                    "ARM64"
                }
                .into(),
            );
        }
        env.extend(plan.env.clone());
        let expanded = plan
            .env
            .iter()
            .map(|(key, value)| {
                (
                    key.clone(),
                    resolve(value, plan, secrets, &github, &env, cache.as_ref()),
                )
            })
            .collect::<Values>();
        env.extend(expanded);
        for (key, value) in &plan.matrix {
            env.insert(format!("MATRIX_{}", key.to_uppercase()), value.clone());
        }
        if let Some(home) = target.home(cache.as_ref()) {
            env.insert("HOME".into(), home);
        }

        let mut group_results = vec![None; plan.conditions.len()];
        let mut last_failed = false;
        for (index, step) in plan.steps.iter().enumerate() {
            let number = index + 1;
            let context = conditions::Context {
                github: Some(&github),
                env: Some(&env),
                outputs: cache.as_ref().map(Cache::outputs),
                failed: last_failed,
                declared_cache_hits: None,
            };
            let outcome = if let Some(group) = step.condition_group {
                match group_results[group] {
                    Some(allowed) => Ok(allowed),
                    None => context
                        .evaluate(&plan.conditions[group])
                        .inspect(|&allowed| {
                            group_results[group] = Some(allowed);
                        }),
                }
            } else {
                context.evaluate(&step.condition)
            };
            if !outcome.with_context(|| format!("step {number} if"))? {
                continue;
            }

            let expand = |text: &str| resolve(text, plan, secrets, &github, &env, cache.as_ref());
            let script = expand(&step.run);
            let cache_step = is_cache(&step.uses);
            let checkout = crate::actions::uses_workspace(step);
            if script.trim().is_empty() && !cache_step && !checkout {
                continue;
            }
            let mut name = expand(&step.name);
            if name.is_empty() && checkout {
                name = format!("uses: {}", step.uses);
            } else if name.is_empty() {
                name = format!("step {number}");
            }
            logger.append(format!("==> {name}\n").as_bytes()).await?;
            if checkout {
                logger
                    .append(format!("Checked out {}\n", job.commit_sha).as_bytes())
                    .await?;
                last_failed = false;
                continue;
            }
            if cache_step {
                let with = step
                    .with
                    .iter()
                    .map(|(key, value)| (key.clone(), expand(value)))
                    .collect();
                if let Some(cache) = cache {
                    let pod = match target {
                        StepTarget::Remote(remote) => Some(remote),
                        _ => None,
                    };
                    let message = cache
                        .restore(
                            &self.client,
                            job,
                            step,
                            &with,
                            pod,
                            index == 0 && matches!(pod, Some(Pod::Guest(_))),
                        )
                        .await;
                    logger.append(format!("{message}\n").as_bytes()).await?;
                }
                logger.end_step().await?;
                last_failed = false;
                continue;
            }

            let result = self
                .run_step(&target, step, &script, &env, expand, logger)
                .await;
            logger.end_step().await?;
            let code = result?;
            last_failed = code != 0;
            if last_failed && !step.continue_on_error {
                return Ok(code);
            }
        }
        logger.end_step().await?;
        Ok(0)
    }

    async fn run_step(
        &self,
        target: &StepTarget<'_>,
        step: &Step,
        script: &str,
        env: &Values,
        resolve: impl Fn(&str) -> String,
        logger: &mut JobLogger<'_>,
    ) -> Result<i32> {
        let directory = within_checkout(&resolve(&step.working_directory))?;
        let windows = matches!(target,StepTarget::Remote(Pod::Guest(g)) if g.windows());
        ensure!(
            !windows
                || (!directory.to_string_lossy().contains(['\\', ':'])
                    && directory
                        .iter()
                        .all(|c| !c.to_string_lossy().ends_with(['.', ' ']))),
            "invalid Windows working directory"
        );
        let shell = if step.shell.is_empty() {
            if windows { "pwsh" } else { "sh" }
        } else {
            &step.shell
        };
        ensure!(
            if windows {
                shell == "pwsh"
            } else {
                matches!(shell, "sh" | "bash")
            },
            "unsupported step shell {shell:?}"
        );
        let mut env = env.clone();
        env.extend(
            step.env
                .iter()
                .map(|(key, value)| (key.clone(), resolve(value))),
        );
        ensure!(
            env.iter()
                .all(|(key, value)| valid_env_name(key) && !value.contains('\0')),
            "invalid workflow environment variable"
        );

        match target {
            StepTarget::Remote(Pod::Kubernetes(kube, pod)) => {
                kube.run_step(pod, &directory, shell, script, &env, logger)
                    .await
            }
            StepTarget::Docker(docker, container) => {
                docker
                    .run_step(container, &directory, shell, script, &env, logger)
                    .await
            }
            StepTarget::Remote(Pod::Guest(g)) => {
                g.run_step(&directory, shell, script, &env, logger).await
            }
            StepTarget::Shell(job) => job.run_step(&directory, shell, script, &env, logger).await,
        }
    }
}

pub(super) fn container_script(directory: Option<&Path>, env: &Values, script: &str) -> String {
    let mut input = String::new();
    if let Some(path) = directory {
        input.push_str(&format!("cd {}\n", shell_quote(&path.to_string_lossy())));
    }
    for (key, value) in env {
        input.push_str(&format!("export {key}={}\n", shell_quote(value)));
    }
    input.push_str(script);
    input.push('\n');
    input
}

fn within_checkout(directory: &str) -> Result<PathBuf> {
    ensure!(
        !directory.starts_with('/') && !directory.contains('\0'),
        "step working directory must be within the checkout"
    );
    let mut path = PathBuf::new();
    for part in directory.split('/') {
        match part {
            "" | "." => {}
            ".." => ensure!(
                path.pop(),
                "step working directory must be within the checkout"
            ),
            _ => path.push(part),
        }
    }
    Ok(path)
}

pub(super) async fn process_step(
    mut command: Command,
    input: &str,
    logger: &mut JobLogger<'_>,
    allow_background: bool,
) -> Result<i32> {
    let (read, write) = UnixStream::pair()?;
    read.set_nonblocking(true)?;
    let stderr: OwnedFd = write.try_clone()?.into();
    let stdout: OwnedFd = write.into();
    let mut output = tokio::net::UnixStream::from_std(read)?;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .kill_on_drop(true);
    let mut child = command.spawn()?;
    drop(command);

    let mut stdin = child.stdin.take().context("step stdin unavailable")?;
    let exited = CancellationToken::new();
    let wait = async {
        let result = child.wait().await.map_err(anyhow::Error::from);
        exited.cancel();
        result
    };
    let writer_exited = &exited;
    let send_script = async move {
        let write = tokio::select! {
            _ = writer_exited.cancelled(), if allow_background => return Ok(()),
            result = stdin.write_all(input.as_bytes()) => result,
        };
        match write {
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            result => result.map_err(anyhow::Error::from),
        }
    };
    let read_log = async {
        let mut buffer = [0; 8192];
        let mut final_output_budget = 256 * 1024;
        let mut flush = interval(Duration::from_secs(1));
        flush.reset();
        flush.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            let size = if allow_background && exited.is_cancelled() {
                // A background process may keep the channel open after the
                // shell exits. Read its buffered tail without waiting for EOF.
                let limit = final_output_budget.min(buffer.len());
                let size =
                    match timeout(Duration::from_millis(40), output.read(&mut buffer[..limit]))
                        .await
                    {
                        Ok(size) => size?,
                        Err(_) => 0,
                    };
                final_output_budget -= size;
                size
            } else {
                tokio::select! {
                    _ = exited.cancelled(), if allow_background => continue,
                    result = output.read(&mut buffer) => result?,
                    _ = flush.tick() => {
                        logger.flush().await?;
                        continue;
                    },
                }
            };
            if size == 0 {
                break;
            }
            logger.append(&buffer[..size]).await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let (status, _, _) = tokio::try_join!(wait, send_script, read_log)?;
    Ok(status.code().unwrap_or(-1))
}

pub(super) fn substitute_job(text: &str, matrix: &Values, secrets: &Values) -> String {
    let result = workflow::substitute("matrix", text, matrix);
    workflow::substitute("secrets", &result, secrets)
}

fn resolve(
    text: &str,
    plan: &Plan,
    secrets: &Values,
    github: &Values,
    env: &Values,
    cache: Option<&Cache>,
) -> String {
    let text = substitute_job(text, &plan.matrix, secrets);
    let text = workflow::substitute("github", &text, github);
    let text = workflow::substitute("env", &text, env);
    match cache {
        Some(cache) => cache.resolve_output(&text),
        None => text,
    }
}
