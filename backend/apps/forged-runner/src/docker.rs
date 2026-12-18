use std::collections::BTreeSet;
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use tempfile::Builder;
use tokio::process::Command;
use tokio::time::timeout;

use crate::ServiceLevel;
use crate::cache::Cache;
use crate::client::{Job, Values};
use crate::state::{CLAIM_LABEL, OWNER_LABEL};
use crate::steps::{self, substitute_job, valid_env_name};
use crate::worker::JobLogger;
use crate::workflow::{Plan, Service, Step};

static REGISTRY_HOST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*$").unwrap());
static IMAGE_DIGEST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"@sha256:[0-9a-f]{64}$").unwrap());
static SERVICE_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9-]{0,62}$").unwrap());

pub struct Policy {
    allowed_registries: BTreeSet<String>,
    require_digest: bool,
    isolated_network: bool,
    service_port_bind: Option<IpAddr>,
}

impl Policy {
    pub fn new(
        registries: &str,
        network: &str,
        require_digest: bool,
        service_port_bind: &str,
    ) -> Result<Self> {
        let isolated_network = match network {
            "" | "bridge" => false,
            "isolated" => true,
            _ => bail!("network mode must be bridge or isolated"),
        };
        let service_port_bind = match service_port_bind.trim() {
            "" => None,
            value => {
                let ip = value
                    .parse::<IpAddr>()
                    .context("service port bind must be an IP address")?
                    .to_canonical();
                ensure!(
                    !ip.is_unspecified(),
                    "service port publishing requires a specific bind IP"
                );
                Some(ip)
            }
        };
        ensure!(
            !isolated_network || service_port_bind.is_none(),
            "service port publishing requires bridge network mode"
        );
        let mut allowed_registries = BTreeSet::new();
        if !registries.trim().is_empty() {
            for registry in registries.split(',') {
                let registry = registry.trim().to_ascii_lowercase();
                validate_registry(&registry)?;
                allowed_registries.insert(registry);
            }
        }
        Ok(Self {
            allowed_registries,
            require_digest,
            isolated_network,
            service_port_bind,
        })
    }

    fn warm_images<'a>(&self, list: &'a str) -> Result<BTreeSet<&'a str>> {
        let images: BTreeSet<_> = list
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        for image in &images {
            self.check_image(image)?;
            ensure!(
                IMAGE_DIGEST.is_match(image) && image.matches('@').count() == 1,
                "preloaded images must use a SHA-256 digest"
            );
        }
        Ok(images)
    }

    pub fn check_job(&self, job: &Job, plan: &Plan) -> Result<()> {
        self.check_image(&job.image).context("job image")?;
        for (name, service) in &plan.services {
            ensure!(
                SERVICE_NAME.is_match(name),
                "service requires a valid DNS name"
            );
            self.service_args(job, service)
                .with_context(|| format!("service {name:?}"))?;
            self.check_image(&service.image)
                .with_context(|| format!("service {name:?} image"))?;
        }
        Ok(())
    }

    fn service_args(&self, job: &Job, service: &Service) -> Result<Vec<String>> {
        let arguments = service.argument_spec()?;
        ensure!(
            arguments.level() as i32 <= job.runner_service_level,
            "service requirements exceed the approved job capabilities, retry after rescheduling in Rust"
        );
        ensure!(
            job.trigger != "merge_queue" || arguments.level() != ServiceLevel::HostPorts,
            "merge queue validation cannot publish service ports"
        );
        arguments.docker_args(self.service_port_bind)
    }

    fn check_image(&self, image: &str) -> Result<()> {
        ensure!(
            !image.is_empty()
                && !image.starts_with('-')
                && !image.contains([' ', '\t', '\r', '\n', '\0']),
            "requires a valid container image"
        );
        if !self.allowed_registries.is_empty() {
            ensure!(
                image.split_once('/').is_some_and(|(registry, _)| {
                    self.allowed_registries
                        .contains(&registry.to_ascii_lowercase())
                }),
                "image must specify an allowed registry explicitly"
            );
        }
        if self.require_digest {
            ensure!(
                IMAGE_DIGEST.is_match(image)
                    && image.bytes().filter(|byte| *byte == b'@').count() == 1,
                "image must be pinned to a SHA-256 digest"
            );
        }
        Ok(())
    }
}

#[test]
fn preloading_respects_registry_and_requires_immutable_references() {
    let policy = Policy::new("registry.example.com", "", false, "").unwrap();
    let image = format!("registry.example.com/tools@sha256:{}", "a".repeat(64));
    assert_eq!(
        policy
            .warm_images(&format!("{image}, {image}"))
            .unwrap()
            .len(),
        1
    );
    assert!(
        policy
            .warm_images("registry.example.com/tools:latest")
            .is_err()
    );
    assert!(
        policy
            .warm_images(&image.replace("registry.", "other."))
            .is_err()
    );
}

fn validate_registry(registry: &str) -> Result<()> {
    const INVALID: &str = "allowed registries must be hostnames with an optional port";
    let (host, port) = if let Some(ipv6) = registry.strip_prefix('[') {
        let (host, rest) = ipv6.split_once(']').context(INVALID)?;
        ensure!(host.parse::<std::net::Ipv6Addr>().is_ok(), "{INVALID}");
        let port = if rest.is_empty() {
            None
        } else {
            Some(rest.strip_prefix(':').context(INVALID)?)
        };
        (host, port)
    } else {
        let (host, port) = registry
            .split_once(':')
            .map_or((registry, None), |(host, port)| (host, Some(port)));
        ensure!(REGISTRY_HOST.is_match(host), "{INVALID}");
        (host, port)
    };
    ensure!(
        host == "localhost" || registry.contains(['.', ':']),
        "{INVALID}"
    );
    if let Some(port) = port {
        ensure!(
            !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()),
            "{INVALID}"
        );
        ensure!(
            port.parse::<u16>().is_ok_and(|port| port > 0),
            "allowed registry port must be between 1 and 65535"
        );
    }
    Ok(())
}

pub struct DockerLimits {
    millis: u32,
    memory_mib: u32,
    cpu_shares: Option<u32>,
    cpuset: Option<String>,
    pub(super) slice: Option<JobSlice>,
}

pub(super) struct JobSlice {
    name: String,
    pub path: PathBuf,
}

impl JobSlice {
    fn parse(name: String) -> Result<Self> {
        let invalid = "expected a dedicated systemd slice in FORGED_RUNNER_DOCKER_SLICE";
        let stem = name.strip_suffix(".slice").context(invalid)?;
        ensure!(
            name.len() <= 255 && !matches!(stem, "system" | "user" | "machine"),
            invalid
        );
        let mut path = PathBuf::from("/sys/fs/cgroup");
        let mut end = 0;
        for part in stem.split('-') {
            ensure!(
                !part.is_empty() && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'),
                invalid
            );
            end += part.len();
            path.push(format!("{}.slice", &stem[..end]));
            end += 1;
        }
        Ok(Self { name, path })
    }
}

struct ContainerLimits<'a> {
    cpus: String,
    memory: String,
    cpu_shares: Option<String>,
    cpuset: Option<&'a str>,
    slice: Option<&'a str>,
}

impl DockerLimits {
    pub fn from_env() -> Result<Self> {
        fn limit(key: &str, default: u32) -> Result<u32> {
            match std::env::var(key) {
                Ok(value) => value.parse().with_context(|| format!("invalid {key}")),
                Err(std::env::VarError::NotPresent) => Ok(default),
                Err(error) => Err(error.into()),
            }
        }
        let optional = |key: &str| -> Result<Option<String>> {
            match std::env::var(key) {
                Ok(value) if !value.is_empty() => Ok(Some(value)),
                Err(std::env::VarError::NotUnicode(_)) => bail!("invalid {key}"),
                _ => Ok(None),
            }
        };
        let mut limits = Self::new(
            limit("FORGED_RUNNER_DOCKER_CPU_MILLIS", 2000)?,
            limit("FORGED_RUNNER_DOCKER_MEMORY_MIB", 2048)?,
            optional("FORGED_RUNNER_DOCKER_CPU_SHARES")?
                .map(|value| value.parse())
                .transpose()
                .context("invalid FORGED_RUNNER_DOCKER_CPU_SHARES")?,
        )?;
        limits.cpuset = optional("FORGED_RUNNER_DOCKER_CPUSET_CPUS")?;
        limits.slice = optional("FORGED_RUNNER_DOCKER_SLICE")?
            .map(JobSlice::parse)
            .transpose()?;
        Ok(limits)
    }

    fn new(millis: u32, memory_mib: u32, cpu_shares: Option<u32>) -> Result<Self> {
        let limits = Self {
            millis,
            memory_mib,
            cpu_shares,
            cpuset: None,
            slice: None,
        };
        limits.per_container(0)?;
        Ok(limits)
    }

    fn per_container(&self, services: usize) -> Result<ContainerLimits<'_>> {
        let count =
            u32::try_from(services.saturating_add(1)).context("too many service containers")?;
        let millis = self.millis / count;
        let memory_mib = self.memory_mib / count;
        let cpu_shares = self.cpu_shares.map(|shares| shares / count);
        ensure!(
            self.cpu_shares.is_none_or(|shares| shares <= 262144)
                && cpu_shares.is_none_or(|shares| shares >= 2),
            "FORGED_RUNNER_DOCKER_CPU_SHARES requires at least 2 shares per container and at most 262144 per job"
        );
        ensure!(
            millis >= 10 && memory_mib >= 6,
            "Docker job budget for {count} containers requires at least 10 millicores and 6 MiB each"
        );
        Ok(ContainerLimits {
            cpus: format!("{}.{:03}", millis / 1000, millis % 1000),
            memory: format!("{memory_mib}m"),
            cpu_shares: cpu_shares.map(|shares| shares.to_string()),
            cpuset: self.cpuset.as_deref(),
            slice: self.slice.as_ref().map(|slice| slice.name.as_str()),
        })
    }

    fn validate_cpuset(value: &str, count: u32) -> Result<()> {
        ensure!(
            value.split(',').all(|range| {
                let (first, last) = range.split_once('-').unwrap_or((range, range));
                [first, last]
                    .iter()
                    .all(|s| s.bytes().all(|b| b.is_ascii_digit()))
                    && matches!((first.parse::<u32>(), last.parse::<u32>()),
                                (Ok(a), Ok(b)) if a <= b && b < count)
            }),
            "invalid FORGED_RUNNER_DOCKER_CPUSET_CPUS for {count} Docker CPUs"
        );
        Ok(())
    }
}

#[test]
fn job_slice_matches_systemd_hierarchy() {
    for name in [
        "",
        "-.slice",
        "system.slice",
        "ci--build.slice",
        "ci/other.slice",
        "../jobs.slice",
        "ci.scope",
        "a-.slice",
    ] {
        assert!(JobSlice::parse(name.into()).is_err());
    }
    let slice = JobSlice::parse("forge-jobs.slice".into()).unwrap();
    assert_eq!(
        slice.path,
        Path::new("/sys/fs/cgroup/forge.slice/forge-jobs.slice")
    );
    let mut limits = DockerLimits::new(1000, 512, None).unwrap();
    limits.slice = Some(slice);
    for services in [0, 2] {
        let budget = limits.per_container(services).unwrap();
        let args = container_args(&budget, "net", "job", "owner", "claim");
        assert!(args.ends_with(&["--cgroup-parent", "forge-jobs.slice"]));
    }
}

#[test]
fn cpu_affinity_applies_to_job_and_services() {
    assert!(DockerLimits::validate_cpuset("0,2-5,7", 8).is_ok());
    for invalid in ["", "-1", "2,3,", "1-0", "1-8", "+1", "1-2-3", "3,,4"] {
        assert!(DockerLimits::validate_cpuset(invalid, 8).is_err());
    }
    let mut limits = DockerLimits::new(1000, 512, None).unwrap();
    limits.cpuset = Some("0,2-5,7".into());
    for services in [0, 2] {
        let budget = limits.per_container(services).unwrap();
        let args = container_args(&budget, "net", "job", "owner", "claim");
        assert!(args.ends_with(&["--cpuset-cpus", "0,2-5,7"]));
    }
}

#[test]
fn docker_cpu_shares_follow_the_job_budget_without_changing_quota() {
    let mut limits = DockerLimits::new(1500, 1024, None).unwrap();
    assert!(limits.per_container(0).unwrap().cpu_shares.is_none());
    limits.cpu_shares = Some(512);
    let budget = limits.per_container(2).unwrap();
    let args = container_args(&budget, "net", "job", "owner", "claim");
    assert!(args.windows(2).any(|pair| pair == ["--cpu-shares", "170"]));
    assert!(args.windows(2).any(|pair| pair == ["--cpus", "0.500"]));
    for (shares, services) in [(0, 0), (1, 0), (5, 2), (262145, 1)] {
        limits.cpu_shares = Some(shares);
        assert!(limits.per_container(services).is_err());
    }
}

#[test]
fn docker_limits_preserve_fractional_cpus_and_reject_unbounded_containers() {
    let budget = DockerLimits::new(750, 1024, None).unwrap();
    let limits = budget.per_container(0).unwrap();
    assert_eq!(limits.cpus, "0.750");
    assert_eq!(limits.memory, "1024m");
    let shared = budget.per_container(2).unwrap();
    assert_eq!(shared.cpus, "0.250");
    assert_eq!(shared.memory, "341m");
    assert!(
        DockerLimits::new(19, 512, None)
            .unwrap()
            .per_container(1)
            .is_err()
    );
    assert!(
        DockerLimits::new(1000, 11, None)
            .unwrap()
            .per_container(1)
            .is_err()
    );
    assert!(DockerLimits::new(0, 2048, None).is_err());
    assert!(DockerLimits::new(2000, 0, None).is_err());
}

#[derive(Default)]
pub struct DockerClaim {
    network: Option<String>,
    containers: Vec<String>,
}

fn resource_id(resource: &str, id: &str) -> Result<String> {
    let id = id.trim();
    ensure!(
        id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "unexpected Docker {resource} ID"
    );
    Ok(id.to_owned())
}

fn verify_idle_network(id: &str, owner: &str, network: &serde_json::Value) -> Result<()> {
    ensure!(
        network["Id"] == id
            && network["Labels"][OWNER_LABEL] == owner
            && network["Containers"]
                .as_object()
                .is_some_and(|entries| entries.is_empty()),
        "Docker job network changed or still in use"
    );
    Ok(())
}

#[test]
fn reused_network_must_be_empty_and_match_the_full_id() {
    let id = "a".repeat(64);
    assert_eq!(resource_id("network", &format!("{id}\n")).unwrap(), id);
    assert!(resource_id("container", &id[..12]).is_err());
    assert!(resource_id("container", &format!("{id}\n{id}")).is_err());
    let mut network =
        serde_json::json!({"Id": id, "Containers": {}, "Labels": {(OWNER_LABEL): "runner"}});
    assert!(verify_idle_network(&id, "runner", &network).is_ok());
    assert!(verify_idle_network(&"b".repeat(64), "runner", &network).is_err());
    assert!(verify_idle_network(&id, "other", &network).is_err());
    network["Containers"]["endpoint"] = serde_json::json!({});
    assert!(verify_idle_network(&id, "runner", &network).is_err());
    assert!(verify_idle_network(&id, "runner", &serde_json::Value::Null).is_err());
}

pub enum DockerJob {
    Attached { args: Vec<String>, image: String },
    Running(String),
}

fn can_run_attached(steps: &[Step]) -> bool {
    let mut commands = steps.iter().filter(|step| {
        !crate::actions::is_cache(&step.uses) && !crate::actions::uses_workspace(step)
    });
    commands
        .next()
        .is_some_and(|step| step.uses.is_empty() && !step.continue_on_error)
        && commands.next().is_none()
}

#[test]
fn attached_jobs_count_commands_outside_runner_cache_actions() {
    let cache: Step = serde_json::from_str(r#"{"uses":"actions/cache@v4"}"#).unwrap();
    let mut command: Step = serde_json::from_str(r#"{"run":"cargo build"}"#).unwrap();
    assert!(can_run_attached(std::slice::from_ref(&command)));
    assert!(can_run_attached(&[cache.clone(), command.clone()]));
    assert!(!can_run_attached(&[cache]));
    assert!(!can_run_attached(&[command.clone(), command.clone()]));
    command.continue_on_error = true;
    assert!(!can_run_attached(std::slice::from_ref(&command)));
    command.continue_on_error = false;
    command.working_directory = "backend".into();
    let mut checkout: Step = serde_json::from_str(r#"{"uses":"actions/checkout@v4"}"#).unwrap();
    assert!(can_run_attached(&[checkout.clone(), command.clone()]));
    checkout.with.insert("path".into(), "source".into());
    assert!(!can_run_attached(&[checkout, command]));
}

pub struct DockerExecutor {
    pub inspector: OnceLock<(reqwest::Client, String)>,
    pub idle_networks: Mutex<Vec<String>>,
    pub limits: DockerLimits,
    pub cli: PathBuf,
    pub policy: Policy,
}

impl DockerExecutor {
    pub async fn local_socket(&self) -> Option<PathBuf> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let host = if std::env::var_os("DOCKER_CONTEXT").is_none()
            && let Ok(host) = std::env::var("DOCKER_HOST")
            && !host.is_empty()
        {
            host
        } else {
            let context = self.docker_output(&[
                "context",
                "inspect",
                "--format",
                "{{.Endpoints.docker.Host}}",
            ]);
            timeout(Duration::from_secs(5), context).await.ok()?.ok()?
        };
        let path = PathBuf::from(host.trim().strip_prefix("unix://")?);
        path.is_absolute().then_some(path)
    }

    pub async fn check_docker(&self) -> Result<ServiceLevel> {
        let socket = self.local_socket().await;
        if self.limits.slice.is_some() {
            ensure!(
                socket.is_some(),
                "Docker job slices require a local Linux engine"
            );
            let info = self
                .docker_output(&[
                    "info",
                    "--format",
                    "{{.CgroupDriver}} {{.CgroupVersion}} {{json .SecurityOptions}}",
                ])
                .await?;
            ensure!(
                info.starts_with("systemd 2 ")
                    && !info.contains("name=rootless")
                    && Path::new("/sys/fs/cgroup/cpu.pressure").is_file(),
                "Docker job slices require host cgroup v2, PSI and a rootful systemd Docker engine"
            );
        }
        if self.limits.cpuset.is_some() || self.limits.cpu_shares.is_some() {
            let info = self
                .docker_output(&["info", "--format", "{{.CPUShares}} {{.CPUSet}} {{.NCPU}}"])
                .await?;
            let mut fields = info.split_whitespace();
            let shares = fields.next() == Some("true");
            ensure!(
                self.limits.cpu_shares.is_none() || shares,
                "Docker CPU shares are unavailable"
            );
            if let Some(cpuset) = &self.limits.cpuset {
                ensure!(
                    fields.next() == Some("true"),
                    "Docker CPU affinity is unavailable"
                );
                let count = fields.next().context("missing Docker CPU count")?;
                DockerLimits::validate_cpuset(cpuset, count.parse()?)?;
            }
        }
        let version = self
            .docker_output(&[
                "version",
                "--format",
                "{{.Server.Version}} {{.Client.Version}} {{.Server.APIVersion}} {{.Client.APIVersion}}",
            ])
            .await?;
        let mut versions = version.split_whitespace();
        let major = |version: Option<&str>| version?.split('.').next()?.parse::<u32>().ok();
        let server = major(versions.next());
        let client = major(versions.next());
        let api = |version: &str| {
            version.split_once('.').is_some_and(|(major, minor)| {
                major
                    .parse::<u32>()
                    .ok()
                    .zip(minor.parse::<u32>().ok())
                    .is_some_and(|version| version >= (1, 44))
            })
        };
        let server_api = versions.next().filter(|version| api(version));
        if let (Some(path), Some(version)) = (socket, server_api)
            && std::env::var_os("DOCKER_API_VERSION").is_none()
        {
            let http = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .unix_socket(path)
                .build()?;
            self.inspector
                .get_or_init(|| (http, format!("http://localhost/v{version}/networks")));
        }
        let supports_start_interval = client.is_some_and(|version| version >= 25)
            && server_api.is_some()
            && versions.next().is_some_and(api);
        if self.policy.isolated_network || self.policy.service_port_bind.is_some() {
            ensure!(
                server.is_some_and(|version| version >= 28),
                "isolated job networks and service port publishing require Docker Engine 28 or later"
            );
        }
        if self.policy.service_port_bind.is_some() {
            ensure!(
                supports_start_interval,
                "service port publishing requires Docker CLI 25 or later and API 1.44 or later"
            );
            return Ok(ServiceLevel::HostPorts);
        }
        Ok(if supports_start_interval {
            ServiceLevel::HealthStartInterval
        } else {
            ServiceLevel::Health
        })
    }

    pub async fn preload(&self) -> Result<()> {
        use futures_util::{TryStreamExt, stream};
        let list = match std::env::var("FORGED_RUNNER_PREPULL_IMAGES") {
            Ok(value) => value,
            Err(std::env::VarError::NotPresent) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let images = self.policy.warm_images(&list)?;
        stream::iter(images.into_iter().map(Ok::<_, anyhow::Error>))
            .try_for_each_concurrent(2, |image| async move {
                timeout(Duration::from_secs(300), async {
                    if self
                        .docker_output(&["image", "inspect", "--format", "{{.Id}}", "--", image])
                        .await
                        .is_err()
                    {
                        self.docker_output(&["image", "pull", "--quiet", "--", image])
                            .await?;
                    }
                    Ok::<_, anyhow::Error>(())
                })
                .await
                .context("Docker image preload timed out")?
            })
            .await
    }

    pub async fn cleanup(&self, owner: &str) -> Result<()> {
        self.idle_networks.lock().unwrap().clear();
        self.cleanup_label(OWNER_LABEL, owner, None).await
    }

    pub async fn cleanup_claim(
        &self,
        scope: &str,
        claim: &DockerClaim,
        completed: bool,
    ) -> Result<()> {
        if completed
            && let Some(network) = &claim.network
            && matches!(
                timeout(
                    Duration::from_secs(30),
                    self.remove_containers(&claim.containers)
                )
                .await,
                Ok(Ok(()))
            )
        {
            self.idle_networks.lock().unwrap().push(network.clone());
            return Ok(());
        }
        self.cleanup_label(CLAIM_LABEL, scope, claim.network.as_deref())
            .await
    }

    async fn remove_containers(&self, containers: &[String]) -> Result<()> {
        if !containers.is_empty() {
            let mut args = vec!["container", "rm", "--force", "--volumes", "--"];
            args.extend(containers.iter().map(String::as_str));
            self.docker_output(&args).await?;
        }
        Ok(())
    }

    async fn cleanup_label(&self, label: &str, value: &str, network: Option<&str>) -> Result<()> {
        timeout(Duration::from_secs(30), async {
            let filter = format!("label={label}={value}");
            let containers = self.resource_ids("container", &filter, true).await?;
            self.remove_containers(&containers).await?;
            let networks = match network {
                Some(id) => vec![id.to_owned()],
                None => self.resource_ids("network", &filter, false).await?,
            };
            if !networks.is_empty() {
                let mut args = vec!["network", "rm", "--"];
                args.extend(networks.iter().map(String::as_str));
                self.docker_output(&args).await?;
            }
            Ok(())
        })
        .await
        .context("Docker resource cleanup timed out")?
    }

    async fn resource_ids(&self, resource: &str, filter: &str, all: bool) -> Result<Vec<String>> {
        let mut args = vec![resource, "ls", "--quiet", "--no-trunc", "--filter", filter];
        if all {
            args.push("--all");
        }
        let out = self.docker_output(&args).await?;
        out.split_whitespace()
            .map(|id| resource_id(resource, id))
            .collect()
    }

    async fn inspect_network(&self, id: &str) -> Result<Option<serde_json::Value>> {
        if let Some((http, base)) = self.inspector.get() {
            let response = http.get(format!("{base}/{id}")).send().await?;
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            return Ok(Some(response.error_for_status()?.json().await?));
        }
        let info = self.docker_output(&["network", "inspect", id]).await;
        match info {
            Ok(info) => {
                let [network]: [serde_json::Value; 1] = serde_json::from_str(&info)?;
                Ok(Some(network))
            }
            Err(_) => Ok(None),
        }
    }

    pub async fn reserve_network(
        &self,
        owner: &str,
        scope: &str,
        resources: &mut DockerClaim,
    ) -> Result<()> {
        resources.network = self.idle_networks.lock().unwrap().pop();
        if let Some(id) = resources.network.as_deref() {
            let inspection = timeout(Duration::from_secs(15), self.inspect_network(id))
                .await
                .context("Docker network inspection timed out")??;
            if let Some(info) = inspection {
                return verify_idle_network(id, owner, &info);
            }
            resources.network = None;
        }
        let label = format!("{OWNER_LABEL}={owner}");
        let claim = format!("{CLAIM_LABEL}={scope}");
        resources.network = Some(
            timeout(Duration::from_secs(30), self.create_network(&label, &claim))
                .await
                .context("Docker network creation timed out")??,
        );
        Ok(())
    }

    async fn create_network(&self, label: &str, claim: &str) -> Result<String> {
        let network = format!("forge-ci-{}", crate::random_hex()?);
        let mut network_args = vec![
            "network", "create", "--driver", "bridge", "--label", label, "--label", claim,
        ];
        if self.policy.isolated_network {
            network_args.extend([
                "--internal",
                "--ipv6=false",
                "--opt",
                "com.docker.network.bridge.gateway_mode_ipv4=isolated",
            ]);
        }
        network_args.push(&network);
        resource_id("network", &self.docker_output(&network_args).await?)
    }

    pub async fn prepare(
        &self,
        (owner, scope, resources): (&str, &str, &mut DockerClaim),
        workspace: &Path,
        job: &Job,
        plan: &Plan,
        secrets: &Values,
        cache: Option<&Cache>,
    ) -> Result<DockerJob> {
        let limits = self.limits.per_container(plan.services.len())?;
        let container = format!("forge-ci-{scope}-job");
        let label = format!("{OWNER_LABEL}={owner}");
        let claim = format!("{CLAIM_LABEL}={scope}");
        let network = resources
            .network
            .as_deref()
            .context("Docker network not reserved")?;

        for (name, service) in &plan.services {
            let mut env_file = Builder::new()
                .prefix("service-")
                .suffix(".env")
                .tempfile_in(workspace.parent().context("missing job directory")?)?;
            for (key, value) in &service.env {
                let value = substitute_job(value, &plan.matrix, secrets);
                ensure!(
                    valid_env_name(key) && !value.contains(['\r', '\n', '\0']),
                    "invalid environment variable in service {name:?}"
                );
                writeln!(env_file, "{key}={value}")?;
            }
            env_file.flush()?;
            let service_name = format!("forge-ci-{scope}-service-{name}");
            let service_args = self
                .policy
                .service_args(job, service)
                .with_context(|| format!("service {name:?}"))?;
            let mut args = container_args(&limits, network, &service_name, &label, &claim);
            args.push("--detach");
            args.extend(service_args.iter().map(String::as_str));
            let env_path = env_file.path().to_string_lossy();
            args.extend([
                "--cap-add",
                "CHOWN",
                "--cap-add",
                "DAC_OVERRIDE",
                "--cap-add",
                "FOWNER",
                "--cap-add",
                "SETUID",
                "--cap-add",
                "SETGID",
                "--network-alias",
                name,
                "--env-file",
                env_path.as_ref(),
                "--",
                &service.image,
            ]);
            resources
                .containers
                .push(resource_id("container", &self.docker_output(&args).await?)?);
        }

        let uid = unsafe { libc::getuid() };
        let gid = unsafe { libc::getgid() };
        let user = format!("{uid}:{gid}");
        let home = format!("HOME={}", cache.map_or("/tmp", Cache::container_home));
        let mount = format!("{}:/workspace", workspace.display());
        let mut args = container_args(&limits, network, &container, &label, &claim);
        if !self.policy.isolated_network {
            args.extend(["--add-host", "host.docker.internal:host-gateway"]);
        }
        args.extend([
            "--user",
            &user,
            "--env",
            &home,
            "--volume",
            &mount,
            "--workdir",
            "/workspace",
        ]);
        if can_run_attached(&plan.steps) {
            args.extend(["--interactive", "--rm", "--log-driver", "none"]);
            return Ok(DockerJob::Attached {
                args: args.into_iter().map(str::to_owned).collect(),
                image: job.image.clone(),
            });
        }
        args.extend([
            "--detach",
            "--entrypoint",
            "/bin/sh",
            "--",
            &job.image,
            "-c",
            "while :; do sleep 3600; done",
        ]);
        let id = resource_id("container", &self.docker_output(&args).await?)?;
        resources.containers.push(id.clone());
        Ok(DockerJob::Running(id))
    }

    pub(super) async fn run_step(
        &self,
        container: &DockerJob,
        directory: &Path,
        shell: &str,
        script: &str,
        env: &Values,
        logger: &mut JobLogger<'_>,
    ) -> Result<i32> {
        let change_dir =
            matches!(container, DockerJob::Attached { .. }) && !directory.as_os_str().is_empty();
        let directory = Path::new("/workspace").join(directory);
        let input = steps::container_script(change_dir.then_some(directory.as_path()), env, script);

        let mut command = Command::new(&self.cli);
        match container {
            DockerJob::Attached { args, image } => {
                command
                    .args(args)
                    .args(["--entrypoint", shell, "--", image, "-eu", "-s"]);
            }
            DockerJob::Running(id) => {
                command
                    .args(["exec", "-i", "--workdir"])
                    .arg(&directory)
                    .args([id.as_str(), shell, "-eu", "-s"]);
            }
        }
        steps::process_step(command, &input, logger, false)
            .await
            .context("Docker job step")
    }

    async fn docker_output(&self, args: &[&str]) -> Result<String> {
        let output = Command::new(&self.cli)
            .args(args)
            .kill_on_drop(true)
            .output()
            .await
            .with_context(|| format!("docker {}", args[0]))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("docker {}: {}: {}", args[0], output.status, stderr.trim());
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

fn container_args<'a>(
    limits: &'a ContainerLimits<'_>,
    network: &'a str,
    name: &'a str,
    label: &'a str,
    claim: &'a str,
) -> Vec<&'a str> {
    let mut args = vec![
        "run",
        "--init",
        "--name",
        name,
        "--network",
        network,
        "--label",
        label,
        "--label",
        claim,
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--cpus",
        &limits.cpus,
        "--memory",
        &limits.memory,
        "--pids-limit",
        "256",
    ];
    if let Some(shares) = &limits.cpu_shares {
        args.extend(["--cpu-shares", shares]);
    }
    if let Some(cpuset) = limits.cpuset {
        args.extend(["--cpuset-cpus", cpuset]);
    }
    if let Some(slice) = limits.slice {
        args.extend(["--cgroup-parent", slice]);
    }
    args
}
