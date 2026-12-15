use std::{
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tokio::{
    io::AsyncWriteExt,
    process::Command,
    time::{sleep, timeout},
};

use crate::{
    actions::shell_quote,
    client::{Job, Values},
    docker::Policy,
    state::{CLAIM_LABEL, OWNER_LABEL},
    steps::{self, valid_env_name},
    worker::JobLogger,
    workflow::{Plan, substitute},
};

pub struct KubernetesConfig {
    pub namespace: String,
    pub cpu_millis: u32,
    pub memory_mib: u32,
    pub storage_mib: u32,
}

impl Default for KubernetesConfig {
    fn default() -> Self {
        Self {
            namespace: String::new(),
            cpu_millis: 2000,
            memory_mib: 2048,
            storage_mib: 8192,
        }
    }
}

impl KubernetesConfig {
    fn validate(&self) -> Result<()> {
        let namespace = &self.namespace;
        ensure!(
            (1..=63).contains(&namespace.len())
                && !namespace.starts_with('-')
                && !namespace.ends_with('-')
                && namespace
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "Kubernetes requires an explicit namespace containing a valid DNS label"
        );
        ensure!(
            self.cpu_millis > 0 && self.memory_mib > 0 && self.storage_mib > 0,
            "Kubernetes resource limits must be positive"
        );
        Ok(())
    }
}

pub(super) struct KubernetesExecutor {
    cli: PathBuf,
    config: KubernetesConfig,
    policy: Policy,
}

impl KubernetesExecutor {
    pub fn new(config: KubernetesConfig, policy: Policy) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            cli: crate::find_cli("kubectl")?,
            config,
            policy,
        })
    }

    pub fn check_job(&self, job: &Job, plan: &Plan) -> Result<()> {
        self.policy.check_job(job, plan)?;
        for (name, service) in &plan.services {
            ensure!(
                service.argument_spec()?.level() == crate::ServiceLevel::Basic,
                "service {name:?}: Docker health options and host ports are unavailable on Kubernetes"
            );
        }
        Ok(())
    }

    fn pod(&self, owner: &str, scope: &str, job: &Job, plan: &Plan) -> Result<Value> {
        let limits = json!({
            "cpu": format!("{}m", self.config.cpu_millis),
            "memory": format!("{}Mi", self.config.memory_mib),
            "ephemeral-storage": format!("{}Mi", self.config.storage_mib),
        });
        let container = |name: &str, image: &str| {
            json!({
                "name": name, "image": image,
                "securityContext": {
                    "allowPrivilegeEscalation": false,
                    "capabilities": {"drop": ["ALL"]},
                },
                "resources": {"requests": limits, "limits": limits},
            })
        };
        let mut build = container("job", &job.image);
        build["workingDir"] = json!("/workspace");
        build["command"] = json!(["/bin/sh", "-c", "while :; do sleep 3600 || exit 1; done"]);
        build["volumeMounts"] = json!([{"name": "workspace", "mountPath": "/workspace"}]);
        let mut containers = vec![build];
        let mut aliases = Vec::new();
        for (name, service) in &plan.services {
            let mut sidecar = container(&format!("service-{}", containers.len()), &service.image);
            let mut env = Vec::new();
            for (key, value) in &service.env {
                let value = substitute("matrix", value, &plan.matrix);
                // Service environments are part of the Pod object. Never expand
                // secrets here. Job scripts and their credentials use exec stdin.
                ensure!(
                    valid_env_name(key) && !value.contains('\0') && !value.contains("${{"),
                    "service {name:?}: Kubernetes accepts only plain or matrix environment values"
                );
                env.push(json!({"name": key, "value": value.replace('$', "$$")}));
            }
            sidecar["env"] = json!(env);
            containers.push(sidecar);
            aliases.push(name.to_ascii_lowercase());
        }
        let mut pod = json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {
                "name": format!("forge-ci-{scope}"),
                "namespace": self.config.namespace,
                "labels": {(OWNER_LABEL): owner, (CLAIM_LABEL): scope},
            },
            "spec": {
                "automountServiceAccountToken": false,
                "enableServiceLinks": false,
                "nodeSelector": {"kubernetes.io/os": "linux"},
                "restartPolicy": "Never",
                "activeDeadlineSeconds": plan.timeout.as_secs(),
                "terminationGracePeriodSeconds": 3,
                "securityContext": {
                    "runAsNonRoot": true, "runAsUser": 1000, "runAsGroup": 1000,
                    "fsGroup": 1000, "seccompProfile": {"type": "RuntimeDefault"}
                },
                "containers": containers,
                "volumes": [{"name": "workspace", "emptyDir": {"sizeLimit": limits["ephemeral-storage"]}}],
            }
        });
        if !aliases.is_empty() {
            pod["spec"]["hostAliases"] = json!([{"ip": "127.0.0.1", "hostnames": aliases}]);
        }
        Ok(pod)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.cli);
        command
            .args(["--namespace", &self.config.namespace])
            .env_remove("FORGED_RUNNER_TOKEN")
            .kill_on_drop(true);
        command
    }

    pub async fn recover(&self, owner: &str) -> Result<()> {
        // Detect insufficient RBAC before claiming work. WebSocket and SPDY
        // transports can require different verbs on the exec subresource.
        for verb in ["get", "list", "watch", "create", "delete"] {
            self.control(&["auth", "can-i", verb, "pods", "--quiet"], None)
                .await
                .with_context(|| format!("check Kubernetes permission: {verb} pods"))?;
        }
        for verb in ["get", "create"] {
            self.control(
                &[
                    "auth",
                    "can-i",
                    verb,
                    "pods",
                    "--subresource=exec",
                    "--quiet",
                ],
                None,
            )
            .await
            .with_context(|| format!("check Kubernetes permission: {verb} pods/exec"))?;
        }
        self.cleanup(owner, None).await
    }

    async fn control(&self, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
        let operation = async {
            let mut child = self
                .command()
                .arg("--request-timeout=15s")
                .args(args)
                .stdin(if input.is_some() {
                    Stdio::piped()
                } else {
                    Stdio::null()
                })
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .context("start kubectl")?;
            let stdin = child.stdin.take();
            let send = async move {
                if let (Some(mut stdin), Some(data)) = (stdin, input) {
                    stdin.write_all(data).await?;
                }
                Ok::<_, std::io::Error>(())
            };
            let (output, sent) = tokio::join!(child.wait_with_output(), send);
            let output = output?;
            if !output.status.success() {
                // Keep cluster diagnostics on the operator's machine.
                eprintln!(
                    "kubectl {}: {}",
                    args[0],
                    String::from_utf8_lossy(&output.stderr).trim()
                );
                let detail = String::from_utf8_lossy(&output.stderr);
                if detail.contains("exceeded quota")
                    || detail.contains("maximum memory usage")
                    || detail.contains("maximum cpu usage")
                {
                    bail!("Kubernetes resource quota or container limit exceeded");
                }
                bail!("kubectl {} failed ({})", args[0], output.status);
            }
            sent.context("write Kubernetes manifest")?;
            Ok(output.stdout)
        };
        timeout(Duration::from_secs(20), operation)
            .await
            .with_context(|| format!("kubectl {} timed out", args[0]))?
    }

    pub async fn cleanup(&self, owner: &str, scope: Option<&str>) -> Result<()> {
        let selector = cleanup_selector(owner, scope);
        let args = [
            "delete",
            "pods",
            "--selector",
            &selector,
            "--ignore-not-found",
            "--output=name",
            "--wait=true",
            "--timeout=12s",
        ];
        let deleted = self.control(&args, None).await;
        // A canceled create request may still be completing at the API server.
        if !matches!(deleted, Ok(names) if scope.is_none() || !names.is_empty()) {
            sleep(Duration::from_secs(1)).await;
            self.control(&args, None).await?;
        }
        Ok(())
    }

    pub async fn prepare(
        &self,
        (owner, scope): (&str, &str),
        workspace: &Path,
        job: &Job,
        plan: &Plan,
        logger: &mut JobLogger<'_>,
    ) -> Result<String> {
        let pod = self.pod(owner, scope, job, plan)?;
        let name = pod["metadata"]["name"]
            .as_str()
            .context("missing Pod name")?;
        logger
            .append(format!("==> Scheduling Kubernetes Pod {name}\n").as_bytes())
            .await?;
        logger.flush().await?;
        let uid = self
            .control(
                &["create", "-f", "-", "-o", "jsonpath={.metadata.uid}"],
                Some(&serde_json::to_vec(&pod)?),
            )
            .await?;
        let mut scheduling_reported = false;
        timeout(Duration::from_secs(180), async {
            loop {
                let state = self
                    .control(&["get", "pod", name, "-o", "json"], None)
                    .await?;
                let current: Value = serde_json::from_slice(&state)?;
                ensure!(
                    !uid.is_empty()
                        && current["metadata"]["uid"]
                            .as_str()
                            .is_some_and(|s| s.as_bytes() == uid),
                    "Kubernetes Pod identity changed during startup"
                );
                if pod_ready(&current["status"])? {
                    return Ok::<_, anyhow::Error>(());
                }
                if !scheduling_reported
                    && current["status"]["conditions"]
                        .as_array()
                        .is_some_and(|conditions| {
                            conditions
                                .iter()
                                .any(|condition| condition["reason"] == "Unschedulable")
                        })
                {
                    logger
                        .append(b"==> Kubernetes scheduler is waiting for a suitable node\n")
                        .await?;
                    logger.flush().await?;
                    scheduling_reported = true;
                }
                sleep(Duration::from_secs(2)).await;
            }
        })
        .await
        .context("Kubernetes Pod did not become ready within 180 seconds")??;
        timeout(Duration::from_secs(600), self.upload(name, workspace))
            .await
            .context("Kubernetes checkout transfer timed out")??;
        logger.append(b"==> Kubernetes checkout ready\n").await?;
        logger.flush().await?;
        Ok(name.to_owned())
    }

    pub(super) async fn upload(&self, pod: &str, workspace: &Path) -> Result<()> {
        let mut upload = self.exec(pod);
        upload.args(["tar", "-xf", "-"]);
        upload_checkout(upload, workspace).await
    }

    pub(super) fn exec(&self, pod: &str) -> Command {
        let mut command = self.command();
        command.args(["exec", "-i", pod, "-c", "job", "--"]);
        command
    }

    pub async fn run_step(
        &self,
        pod: &str,
        directory: &Path,
        shell: &str,
        script: &str,
        env: &Values,
        logger: &mut JobLogger<'_>,
    ) -> Result<i32> {
        let path = Path::new("/workspace/checkout").join(directory);
        let input = step_input(&path, env, script);
        let mut command = self.exec(pod);
        command.args([shell, "-eu", "-s"]);
        let code = steps::process_step(command, &input, logger, false)
            .await
            .context("Kubernetes job step")?;
        if code != 0 {
            let state = self
                .control(&["get", "pod", pod, "-o", "json"], None)
                .await?;
            let current: Value = serde_json::from_slice(&state)?;
            ensure!(
                pod_ready(&current["status"])?,
                "Kubernetes Pod is no longer ready"
            );
        }
        Ok(code)
    }
}

fn step_input(path: &Path, env: &Values, script: &str) -> String {
    format!(
        "cd {}\n{}",
        shell_quote(&path.to_string_lossy()),
        steps::container_script(env, script)
    )
}

fn cleanup_selector(owner: &str, scope: Option<&str>) -> String {
    let mut selector = format!("{OWNER_LABEL}={owner}");
    if let Some(scope) = scope {
        selector.push_str(&format!(",{CLAIM_LABEL}={scope}"));
    }
    selector
}

fn pod_ready(status: &Value) -> Result<bool> {
    if let Some(containers) = status["containerStatuses"].as_array() {
        for container in containers {
            let state = &container["state"];
            if let Some(reason) = state["terminated"]["reason"].as_str() {
                bail!("Kubernetes container terminated: {reason}");
            }
            if let Some(
                reason @ ("InvalidImageName"
                | "ErrImageNeverPull"
                | "ImagePullBackOff"
                | "CreateContainerConfigError"
                | "CreateContainerError"),
            ) = state["waiting"]["reason"].as_str()
            {
                bail!("Kubernetes container failed to start: {reason}");
            }
        }
    }
    match status["phase"].as_str() {
        Some("Failed" | "Succeeded") => bail!(
            "Kubernetes Pod terminated: {}",
            status["reason"].as_str().unwrap_or("unknown reason")
        ),
        Some("Running") => Ok(status["conditions"].as_array().is_some_and(|conditions| {
            conditions
                .iter()
                .any(|condition| condition["type"] == "Ready" && condition["status"] == "True")
        })),
        _ => Ok(false),
    }
}

async fn upload_checkout(mut command: Command, workspace: &Path) -> Result<()> {
    // The socket provides backpressure and closes the writer on cancellation.
    let (reader, writer) = UnixStream::pair()?;
    writer.set_write_timeout(Some(Duration::from_secs(60)))?;
    let mut child = command
        .stdin(Stdio::from(OwnedFd::from(reader)))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("start Kubernetes checkout transfer")?;
    drop(command);
    let workspace = workspace.to_owned();
    let pack = tokio::task::spawn_blocking(move || {
        let mut archive = tar::Builder::new(writer);
        archive.follow_symlinks(false);
        archive.append_dir_all("checkout", workspace)?;
        archive.finish()
    });
    let (status, result) = tokio::join!(child.wait(), pack);
    ensure!(
        status?.success(),
        "Kubernetes checkout transfer failed; job image requires tar and writable /workspace"
    );
    result?.context("stream Git checkout to Kubernetes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    #[test]
    fn namespace_and_resource_limits_are_required() {
        let mut config = KubernetesConfig::default();
        for name in ["", "bad.name", "-flag", "CAPS", "x-", &"a".repeat(64)] {
            config.namespace = name.into();
            assert!(config.validate().is_err());
        }
        config.namespace = "forge-ci".into();
        assert!(config.validate().is_ok());
        config.cpu_millis = 0;
        assert!(config.validate().is_err());
        config.cpu_millis = 500;
        config.storage_mib = 0;
        assert!(config.validate().is_err());
    }

    #[test]
    fn pod_is_claim_scoped_and_omits_job_credentials() -> Result<()> {
        let executor = KubernetesExecutor {
            cli: PathBuf::from("kubectl"),
            config: KubernetesConfig {
                namespace: "forge-ci".into(),
                cpu_millis: 750,
                memory_mib: 1024,
                storage_mib: 4096,
            },
            policy: Policy::new("registry.example.org", "", false, "")?,
        };
        let job = Job {
            name: "build".into(),
            image: "registry.example.org/build:1".into(),
            token: crate::random_hex()?,
            ..Job::default()
        };
        let workspace = tempfile::tempdir()?;
        let mut plan = crate::workflow::load(
            workspace.path(),
            &job,
            Some(
                br#"
jobs:
  build:
    timeout-minutes: 7
    services:
      db:
        image: registry.example.org/db:1
        env:
          NAME: "$(OTHER)"
    steps:
      - run: echo ${{ secrets.NAME }}
"#,
            ),
        )?;
        executor.check_job(&job, &plan)?;
        let pod = executor.pod("owner", "claim", &job, &plan)?;
        let metadata = &pod["metadata"];
        assert_eq!(metadata["namespace"], "forge-ci");
        assert_eq!(metadata["labels"][OWNER_LABEL], "owner");
        assert_eq!(metadata["labels"][CLAIM_LABEL], "claim");
        assert_eq!(
            cleanup_selector("owner", None),
            format!("{OWNER_LABEL}=owner")
        );
        assert_eq!(
            cleanup_selector("owner", Some("claim")),
            format!("{OWNER_LABEL}=owner,{CLAIM_LABEL}=claim")
        );
        assert!(!pod.to_string().contains(&job.token));
        assert!(!pod.to_string().contains("secrets.NAME"));
        let spec = &pod["spec"];
        assert_eq!(spec["activeDeadlineSeconds"], 420);
        assert_eq!(spec["securityContext"]["runAsNonRoot"], true);
        assert_eq!(spec["automountServiceAccountToken"], false);
        assert_eq!(spec["restartPolicy"], "Never");
        assert_eq!(spec["volumes"][0]["emptyDir"]["sizeLimit"], "4096Mi");
        assert_eq!(spec["hostAliases"][0]["hostnames"][0], "db");
        assert_eq!(spec["containers"][1]["env"][0]["value"], "$$(OTHER)");
        assert!(spec["containers"][1]["volumeMounts"].is_null());
        for container in spec["containers"].as_array().unwrap() {
            let resources = &container["resources"];
            assert_eq!(resources["requests"], resources["limits"]);
            assert_eq!(resources["limits"]["cpu"], "750m");
            assert_eq!(resources["limits"]["memory"], "1024Mi");
            assert_eq!(
                container["securityContext"]["allowPrivilegeEscalation"],
                false
            );
        }
        plan.services
            .get_mut("db")
            .unwrap()
            .env
            .insert("NAME".into(), "${{ secrets.NAME }}".into());
        assert!(executor.pod("owner", "claim", &job, &plan).is_err());
        plan.services.get_mut("db").unwrap().image = "unknown/db:1".into();
        assert!(executor.check_job(&job, &plan).is_err());
        Ok(())
    }

    #[test]
    fn waits_for_ready_and_reports_startup_failures() -> Result<()> {
        assert!(!pod_ready(&json!({"phase":"Pending"}))?);
        assert!(!pod_ready(
            &json!({"phase":"Running","conditions":[{"type":"Ready","status":"False"}]})
        )?);
        assert!(pod_ready(
            &json!({"phase":"Running","conditions":[{"type":"Ready","status":"True"}]})
        )?);
        assert!(pod_ready(&json!({"phase":"Failed"})).is_err());
        let stopped =
            json!({"containerStatuses":[{"state":{"terminated":{"reason":"OOMKilled"}}}]});
        assert!(
            pod_ready(&stopped)
                .unwrap_err()
                .to_string()
                .contains("OOMKilled")
        );
        let waiting =
            json!({"containerStatuses":[{"state":{"waiting":{"reason":"ImagePullBackOff"}}}]});
        assert!(
            pod_ready(&waiting)
                .unwrap_err()
                .to_string()
                .contains("ImagePullBackOff")
        );
        Ok(())
    }

    #[tokio::test]
    async fn step_stdin_preserves_quoted_paths_values_and_exit_status() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("it's a $(false) path");
        fs::create_dir(&path)?;
        let value = "quotes' and\n\"$(false)\"";
        let env = Values::from([("BUILD_VALUE".to_string(), value.to_owned())]);
        let input = step_input(
            &path,
            &env,
            "printf '%s' \"$BUILD_VALUE\" > result; exit 27",
        );
        let mut shell = Command::new("/bin/sh")
            .args(["-eu", "-s"])
            .stdin(Stdio::piped())
            .spawn()?;
        shell
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .await?;
        assert_eq!(shell.wait().await?.code(), Some(27));
        assert_eq!(fs::read_to_string(path.join("result"))?, value);
        Ok(())
    }

    #[tokio::test]
    async fn checkout_stream_preserves_git_metadata_and_does_not_follow_symlinks() -> Result<()> {
        let source = tempfile::tempdir()?;
        let destination = tempfile::tempdir()?;
        let checkout = source.path().join("checkout");
        fs::create_dir_all(checkout.join(".git"))?;
        fs::write(checkout.join(".git/HEAD"), "revision")?;
        fs::write(source.path().join("private"), "outside")?;
        symlink("../private", checkout.join("link"))?;
        fs::write(checkout.join("script"), "#!/bin/sh\nexit 0\n")?;
        fs::set_permissions(checkout.join("script"), fs::Permissions::from_mode(0o755))?;
        let mut tar = Command::new("tar");
        tar.args(["-xf", "-"]).current_dir(destination.path());
        timeout(Duration::from_secs(10), upload_checkout(tar, &checkout)).await??;
        let transferred = destination.path().join("checkout");
        assert_eq!(
            fs::read_to_string(transferred.join(".git/HEAD"))?,
            "revision"
        );
        assert_eq!(
            fs::read_link(transferred.join("link"))?,
            Path::new("../private")
        );
        assert!(!transferred.join("link").exists());
        assert!(
            Command::new(transferred.join("script"))
                .status()
                .await?
                .success()
        );
        assert!(
            upload_checkout(Command::new("false"), &checkout)
                .await
                .is_err()
        );
        Ok(())
    }
}
