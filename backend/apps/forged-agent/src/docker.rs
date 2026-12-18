use crate::{Agent, Config, WEB_MOUNT, artifact::BINARIES, client, valid_hash};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    time::{sleep, timeout},
};

pub struct Docker {
    http: reqwest::Client,
    base: String,
}
#[derive(Default)]
pub struct Container {
    pub id: String,
    pub started: String,
    pub running: bool,
    pub paused: bool,
    pub restarting: bool,
    pub raw: Value,
}
impl Container {
    pub fn same(&self, c: &Self) -> bool {
        self.id == c.id
            && self.started == c.started
            && self.running == c.running
            && self.paused == c.paused
            && self.restarting == c.restarting
    }
    pub fn deployed(&self) -> Option<&str> {
        self.raw["Config"]["Labels"]["org.opencontainers.image.revision"].as_str()
    }
    fn env(&self) -> Result<BTreeMap<String, String>> {
        let mut vars = BTreeMap::new();
        for pair in self.raw["Config"]["Env"]
            .as_array()
            .context("missing environment")?
        {
            let (key, value) = pair
                .as_str()
                .and_then(|kv| kv.split_once('='))
                .context("invalid environment")?;
            if matches!(key, "HOME" | "PATH") {
                continue;
            }
            ensure!(
                (key.starts_with("FORGED_")
                    || matches!(
                        key,
                        "PUBLIC_URLS" | "MALLOC_ARENA_MAX" | "MALLOC_MMAP_THRESHOLD_"
                    ))
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'),
                "unrecognized container environment key {key}"
            );
            vars.insert(key.into(), value.into());
        }
        Ok(vars)
    }
    pub fn options(&self, config: &Config, web: &Path) -> Result<Vec<String>> {
        let host = &self.raw["HostConfig"];
        let service = &config.service;
        let network = format!("{service}-net");
        let data = format!("{service}-data:/data");
        let mount = format!("{}:{WEB_MOUNT}:ro", web.display());
        let binds = host["Binds"].as_array().context("missing bind mounts")?;
        let key_file = "/run/secrets/forged-backup";
        let secret = format!("/etc/{service}/backup.passphrase:{key_file}:ro");
        let has_secret = binds.iter().any(|v| v.as_str() == Some(&secret));
        let vars = self.env()?;
        let configured = vars
            .get("FORGED_BACKUP_PASSPHRASE_FILE")
            .map(String::as_str);
        ensure!(
            configured == has_secret.then_some(key_file),
            "missing or unexpected backup key mount"
        );
        let ports = host["PortBindings"].as_object().context("missing ports")?;
        ensure!(
            self.raw["Name"] == format!("/{service}")
                && host["NetworkMode"] == network
                && self.raw["Config"]["User"] == "forged"
                && binds.len() == 2 + usize::from(has_secret)
                && binds.contains(&Value::String(data.clone()))
                && binds.contains(&Value::String(mount.clone()))
                && ports.len() == 2,
            "unexpected network, user or mounts"
        );
        let mut args = vec![
            "--restart".into(),
            "no".into(),
            "--network".into(),
            network,
            "--volume".into(),
            data,
            "--volume".into(),
            mount,
        ];
        args.extend(resource_options(host)?);
        if has_secret {
            args.extend(["--volume".into(), secret]);
        }
        for (port, external) in [
            ("2222/tcp", config.ssh_port),
            ("8080/tcp", config.http_port),
        ] {
            let bindings = ports
                .get(port)
                .and_then(Value::as_array)
                .context("missing port")?;
            ensure!(
                bindings.len() == 1
                    && bindings[0]["HostPort"]
                        .as_str()
                        .and_then(|s| s.parse::<u16>().ok())
                        == Some(external),
                "unexpected port"
            );
            let prefix = match bindings[0]["HostIp"].as_str() {
                Some("") => "",
                Some("127.0.0.1") => "127.0.0.1:",
                _ => anyhow::bail!("unexpected bind address"),
            };
            args.extend(["--publish".into(), format!("{prefix}{external}:{port}")]);
        }
        Ok(args)
    }
}
fn resource_options(host: &Value) -> Result<Vec<String>> {
    let mut args = Vec::new();
    for (field, flag) in [
        ("Memory", "--memory"),
        ("MemorySwap", "--memory-swap"),
        ("MemoryReservation", "--memory-reservation"),
        ("MemorySwappiness", "--memory-swappiness"),
        ("NanoCpus", "--cpus"),
        ("CpuPeriod", "--cpu-period"),
        ("CpuQuota", "--cpu-quota"),
        ("CpuShares", "--cpu-shares"),
        ("PidsLimit", "--pids-limit"),
        ("BlkioWeight", "--blkio-weight"),
    ] {
        if host[field].is_null() {
            continue;
        }
        let n = host[field]
            .as_i64()
            .with_context(|| format!("invalid {field}"))?;
        if n == 0 && field != "MemorySwappiness" {
            continue;
        }
        let value = if field == "NanoCpus" {
            ensure!(n > 0, "invalid CPU limit");
            format!("{}.{:09}", n / 1_000_000_000, n % 1_000_000_000)
        } else {
            n.to_string()
        };
        args.extend([flag.to_owned(), value]);
    }
    for (field, flag) in [
        ("CpusetCpus", "--cpuset-cpus"),
        ("CpusetMems", "--cpuset-mems"),
    ] {
        if let Some(set) = host[field].as_str().filter(|s| !s.is_empty()) {
            args.extend([flag.to_owned(), set.to_owned()]);
        }
    }
    Ok(args)
}

#[test]
fn rollout_keeps_resource_limits() -> Result<()> {
    let limits = serde_json::json!({"Memory":536870912,"MemorySwap":-1,"NanoCpus":1250000000,"CpuQuota":0,"PidsLimit":256,"CpusetCpus":"1-3","MemorySwappiness":0});
    assert_eq!(
        resource_options(&limits)?,
        [
            "--memory",
            "536870912",
            "--memory-swap",
            "-1",
            "--memory-swappiness",
            "0",
            "--cpus",
            "1.250000000",
            "--pids-limit",
            "256",
            "--cpuset-cpus",
            "1-3"
        ]
    );
    assert!(resource_options(&serde_json::json!({"Memory":"unknown"})).is_err());
    assert!(resource_options(&serde_json::json!({"Memory":0,"PidsLimit":null} ))?.is_empty());
    Ok(())
}

impl Docker {
    pub async fn connect() -> Result<Self> {
        let http = client().unix_socket("/var/run/docker.sock").build()?;
        let version = http
            .get("http://localhost/version")
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        let version = version["ApiVersion"]
            .as_str()
            .context("missing Docker version")?;
        ensure!(
            version.bytes().all(|b| b.is_ascii_digit() || b == b'.'),
            "invalid Docker API version"
        );
        Ok(Self {
            http,
            base: format!("http://localhost/v{version}/containers"),
        })
    }
    pub async fn inspect(&self, name: &str) -> Result<Option<Container>> {
        let response = self
            .http
            .get(format!("{}/{name}/json", self.base))
            .send()
            .await?;
        if response.status() == 404 {
            return Ok(None);
        }
        let raw = response.error_for_status()?.json::<Value>().await?;
        ensure!(
            raw["HostConfig"]["RestartPolicy"]["Name"] == "no",
            "Docker restart policy must be no"
        );
        let id = raw["Id"].as_str().context("missing container id")?;
        ensure!(id.len() == 64 && valid_hash(id), "invalid Docker id");
        let state = &raw["State"];
        Ok(Some(Container {
            id: id.into(),
            started: state["StartedAt"]
                .as_str()
                .context("missing StartedAt")?
                .into(),
            running: state["Running"]
                .as_bool()
                .context("missing running state")?,
            paused: state["Paused"].as_bool().context("missing pause state")?,
            restarting: state["Restarting"]
                .as_bool()
                .context("missing restart state")?,
            raw,
        }))
    }
}
fn cli() -> Command {
    let mut c = Command::new("/usr/bin/docker");
    c.args(["--host", "unix:///var/run/docker.sock"])
        .kill_on_drop(true)
        .stdin(Stdio::null());
    c
}
async fn execute(c: &mut Command, secs: u64) -> Result<String> {
    let result = timeout(Duration::from_secs(secs), c.output())
        .await
        .context("docker timeout")??;
    ensure!(
        result.status.success(),
        "docker failed with {}",
        result.status
    );
    Ok(String::from_utf8(result.stdout)?.trim().into())
}
pub async fn command(args: &[&str], secs: u64) -> Result<String> {
    execute(cli().args(args), secs)
        .await
        .with_context(|| format!("docker {}", args[0]))
}
pub async fn stop(id: &str) -> Result<()> {
    command(&["stop", "--timeout", "30", id], 40).await?;
    Ok(())
}
pub async fn start(id: &str) -> Result<()> {
    command(&["start", id], 20).await?;
    Ok(())
}

pub async fn drain(id: &str) -> Result<Option<Child>> {
    let mut child = cli()
        .args(["exec", "-i", id, "forged", "ci-drain"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut lines = BufReader::new(child.stdout.take().context("missing drain pipe")?).lines();
    let reply = timeout(Duration::from_secs(15), lines.next_line()).await??;
    if reply.as_deref() == Some("busy") {
        return Ok(None);
    }
    ensure!(
        reply.as_deref() == Some("idle") && child.try_wait()?.is_none(),
        "CI did not drain"
    );
    if !command(&["ps", "-q", "--filter", "label=dev.forged.ci.runner"], 5)
        .await?
        .is_empty()
    {
        return Ok(None);
    }
    ensure!(child.try_wait()?.is_none(), "lost CI admission lock");
    Ok(Some(child))
}

pub async fn build(dir: &Path, revision: &str, tag: &str) -> Result<String> {
    std::fs::write(
        dir.join("Dockerfile"),
        format!(
            "FROM forged-runtime:24.04\nCOPY {} /usr/local/bin/\n",
            BINARIES.join(" ")
        ),
    )?;
    let iid = dir.join("image.id");
    execute(
        cli()
            .env("DOCKER_BUILDKIT", "0")
            .args([
                "build",
                "--network",
                "none",
                "--tag",
                tag,
                "--label",
                &format!("org.opencontainers.image.revision={revision}"),
                "--iidfile",
            ])
            .arg(&iid)
            .arg(dir),
        180,
    )
    .await
    .context("build candidate")?;
    let id = std::fs::read_to_string(iid)?;
    let image = id.trim();
    ensure!(
        image
            .strip_prefix("sha256:")
            .is_some_and(|s| s.len() == 64 && valid_hash(s)),
        "invalid built image ID"
    );
    for bin in BINARIES {
        let version = command(
            &[
                "run",
                "--rm",
                "--network",
                "none",
                "--entrypoint",
                &format!("/usr/local/bin/{bin}"),
                image,
                "--version",
            ],
            20,
        )
        .await?;
        ensure!(
            version == format!("{bin} {revision}"),
            "wrong version for {bin}"
        );
    }
    command(
        &["run", "--rm", "--network", "none", image, "self-test"],
        30,
    )
    .await?;
    Ok(image.to_owned())
}
pub fn schema_ready(status: &Value) -> bool {
    let Some(applied) = status["applied"].as_array() else {
        return false;
    };
    applied.first().and_then(Value::as_i64) == Some(1)
        && applied
            .windows(2)
            .all(|pair| matches!((pair[0].as_i64(), pair[1].as_i64()), (Some(a), Some(b)) if a < b))
        && ["pending", "unknown"]
            .iter()
            .all(|key| status[key].as_array().is_some_and(Vec::is_empty))
}
pub async fn deployed_schema(current: &Container) -> Result<Value> {
    Ok(serde_json::from_str(
        &command(&["exec", &current.id, "forged", "schema", "status"], 30).await?,
    )?)
}
#[test]
fn release_requires_complete_schema_status() {
    let mut status = serde_json::json!({"applied":[1,3],"pending":[],"unknown":[]});
    assert!(schema_ready(&status));
    for key in ["pending", "unknown"] {
        status[key] = serde_json::json!([2]);
        assert!(!schema_ready(&status));
        status[key] = serde_json::json!([]);
    }
    for applied in ["null", "[]", "[2]", "[1,1]", "[1,3,2]", "[1,\"2\"]"] {
        status["applied"] = serde_json::from_str(applied).unwrap();
        assert!(!schema_ready(&status));
    }
}
pub async fn schema_matches(current: &Container, image: &str) -> Result<bool> {
    let vars = current.env()?;
    ensure!(
        vars.get("FORGED_DB_DRIVER")
            .is_some_and(|v| v == "postgres"),
        "automatic upgrade requires PostgreSQL"
    );
    let mut cmd = cli();
    cmd.args([
        "run",
        "--rm",
        "--network",
        current.raw["HostConfig"]["NetworkMode"]
            .as_str()
            .context("missing network")?,
    ]);
    for name in ["FORGED_DB_DRIVER", "FORGED_DATABASE_URL"] {
        cmd.args(["--env", name]).env(
            name,
            vars.get(name).context("missing database configuration")?,
        );
    }
    let candidate: Value =
        serde_json::from_str(&execute(cmd.args([image, "schema", "status"]), 30).await?)?;
    Ok(deployed_schema(current).await? == candidate && schema_ready(&candidate))
}
impl Agent {
    pub async fn container(&self) -> Result<Container> {
        self.docker
            .inspect(&self.config.service)
            .await?
            .context("service container missing")
    }
    pub async fn create(&self, current: &Container, image: &str, name: &str) -> Result<String> {
        let mut cmd = cli();
        cmd.args([
            "create",
            "--name",
            name,
            "--label",
            &format!("dev.forged.agent.previous={}", current.id),
        ])
        .args(current.options(&self.config, &self.web)?);
        let mut vars = current.env()?;
        if self.config.encrypt_backups && !vars.contains_key("FORGED_BACKUP_PASSPHRASE_FILE") {
            ensure!(
                !vars.contains_key("FORGED_BACKUP_PASSPHRASE"),
                "remove inline backup credential before mounting a file"
            );
            cmd.args([
                "--volume",
                &format!(
                    "/etc/{}/backup.passphrase:/run/secrets/forged-backup:ro",
                    self.config.service
                ),
            ]);
            vars.insert(
                "FORGED_BACKUP_PASSPHRASE_FILE".into(),
                "/run/secrets/forged-backup".into(),
            );
        }
        vars.insert("FORGED_WEB_DIR".into(), format!("{WEB_MOUNT}/current"));
        for (key, value) in vars {
            cmd.arg("--env").arg(&key).env(key, value);
        }
        let id = execute(cmd.args([image, "serve"]), 30)
            .await
            .context("create candidate")?;
        ensure!(valid_hash(&id) && id.len() == 64, "invalid candidate id");
        Ok(id)
    }
    pub async fn wait_ready(&self, id: &str) -> Result<()> {
        timeout(Duration::from_secs(45), async {
            let mut successes = 0;
            loop {
                let c = self.container().await?;
                ensure!(
                    c.id == id && c.running && !c.restarting && !c.paused,
                    "container stopped or replaced"
                );
                if self.api.ready().await {
                    successes += 1;
                    if successes == 3 {
                        return Ok(());
                    }
                } else {
                    successes = 0;
                }
                sleep(Duration::from_secs(1)).await;
            }
        })
        .await
        .context("readiness deadline exceeded")?
    }
}
