use std::{
    env,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use crate::{
    client::{Job, Values},
    resources::{VmBudget, VmSpec},
    steps,
    worker::JobLogger,
    workflow::Plan,
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use tokio::{
    process::Command,
    time::{sleep, timeout},
};

pub(super) struct Platform {
    pub target: String,
    pub os: String,
    pub arch: String,
    backend: Backend,
    api_port: Option<u16>,
    guest_exec: Option<PathBuf>,
}

enum Backend {
    Shell(i64),
    Ssh(i64, Ssh),
    Cocoon {
        cli: PathBuf,
        template: String,
        mac: Option<Ssh>,
        spec: VmSpec,
    },
}

struct Ssh {
    cli: PathBuf,
    host: String,
    port: Option<u16>,
}

fn setting(key: &str) -> Result<String> {
    let value = env::var(key).with_context(|| format!("{key} is required"))?;
    ensure!(
        !value.is_empty()
            && value.len() <= 128
            && !value.starts_with('-')
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
        "invalid {key}"
    );
    Ok(value)
}

fn trust() -> Result<i64> {
    let id = setting("FORGED_RUNNER_TRUSTED_REPO_ID")?.parse::<i64>()?;
    ensure!(id > 0, "trusted repository ID must be positive");
    Ok(id)
}

impl Ssh {
    fn new(mac: bool) -> Result<Self> {
        let port = if mac {
            let port = setting("FORGED_RUNNER_MACOS_PORT")?.parse::<u16>()?;
            ensure!(port >= 1024, "invalid macOS SSH port");
            Some(port)
        } else {
            None
        };
        Ok(Self {
            cli: crate::find_cli("ssh")?,
            host: setting("FORGED_RUNNER_SSH_HOST")?,
            port,
        })
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.cli);
        cmd.args([
            "-T",
            "-oBatchMode=yes",
            "-oStrictHostKeyChecking=yes",
            "-oClearAllForwardings=yes",
            "-oForwardAgent=no",
            "-oControlPath=none",
            "-oConnectTimeout=5",
            "-oServerAliveInterval=10",
            "-oServerAliveCountMax=3",
        ]);
        if let Some(port) = self.port {
            cmd.arg("-oHostName=127.0.0.1")
                .arg("-p")
                .arg(port.to_string());
        }
        cmd.env_remove("FORGED_RUNNER_TOKEN").arg(&self.host);
        cmd
    }
}

fn vm_command(cli: &Path) -> Command {
    let mut cmd = Command::new(cli);
    cmd.arg("vm")
        .env_remove("FORGED_RUNNER_TOKEN")
        .kill_on_drop(true)
        .stdin(Stdio::null());
    cmd
}

async fn control(command: &mut Command) -> Result<()> {
    let status = timeout(
        Duration::from_secs(120),
        command
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status(),
    )
    .await
    .context("environment operation timed out")??;
    ensure!(status.success(), "environment operation failed: {status}");
    Ok(())
}

fn prefix(owner: &str) -> String {
    format!("forge-{}-", &owner[..16])
}

async fn machines(cli: &Path) -> Result<Vec<(String, Option<PathBuf>)>> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Vm {
        Mac {
            name: String,
        },
        Standard {
            config: Config,
            vsock_socket: Option<PathBuf>,
        },
    }
    #[derive(serde::Deserialize)]
    struct Config {
        name: String,
    }
    let output = timeout(
        Duration::from_secs(15),
        vm_command(cli).args(["list", "-o", "json"]).output(),
    )
    .await??;
    ensure!(output.status.success(), "cannot list Cocoon environments");
    let entries: Option<Vec<Vm>> = serde_json::from_slice(&output.stdout)?;
    Ok(entries
        .unwrap_or_default()
        .into_iter()
        .map(|v| match v {
            Vm::Mac { name } => (name, None),
            Vm::Standard {
                config,
                vsock_socket,
            } => (config.name, vsock_socket),
        })
        .collect())
}

async fn owned(cli: &Path, owner: &str) -> Result<Vec<String>> {
    let prefix = prefix(owner);
    Ok(machines(cli)
        .await?
        .into_iter()
        .map(|(name, _)| name)
        .filter(|n| {
            n.strip_prefix(&prefix)
                .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        })
        .collect())
}

impl Platform {
    pub fn new(mode: &str, config: &crate::RunnerConfig) -> Result<Self> {
        let (os, arch) = if mode == "shell" {
            (
                env::consts::OS.to_owned(),
                match env::consts::ARCH {
                    "aarch64" => "arm64",
                    "x86_64" => "amd64",
                    _ => bail!("unsupported shell architecture"),
                }
                .to_owned(),
            )
        } else {
            (setting("FORGED_RUNNER_OS")?, setting("FORGED_RUNNER_ARCH")?)
        };
        ensure!(
            matches!(os.as_str(), "windows" | "linux" | "macos")
                && matches!(arch.as_str(), "amd64" | "arm64"),
            "unsupported runner platform"
        );
        let backend = match mode {
            "shell" => {
                ensure!(unsafe { libc::geteuid() } != 0, "refusing root host shell");
                Backend::Shell(trust()?)
            }
            "ssh" => Backend::Ssh(trust()?, Ssh::new(false)?),
            "cocoon" => {
                ensure!(cfg!(target_os = "linux"), "Cocoon requires Linux");
                let mac = os == "macos";
                ensure!(!mac || arch == "amd64", "cocoon-macos requires amd64");
                Backend::Cocoon {
                    cli: crate::find_cli(if mac { "cocoon-macos" } else { "cocoon" })?,
                    template: setting("FORGED_RUNNER_TEMPLATE")?,
                    mac: if mac { Some(Ssh::new(true)?) } else { None },
                    spec: VmSpec::from_env()?,
                }
            }
            _ => bail!("unsupported platform executor"),
        };
        ensure!(
            !matches!(&backend, Backend::Cocoon { .. })
                || (arch == "amd64" && cfg!(target_arch = "x86_64"))
                || (arch == "arm64" && cfg!(target_arch = "aarch64")),
            "Cocoon requires the host CPU architecture"
        );
        let api_port = if env::var_os("FORGED_RUNNER_VSOCK_API").is_some() {
            let url = crate::client::parse_url(&config.server)?;
            ensure!(
                mode == "cocoon"
                    && os == "linux"
                    && setting("FORGED_RUNNER_VSOCK_API")? == "1"
                    && config.job_api_url.is_empty()
                    && url.host_str() == Some("127.0.0.1")
                    && url.path() == "/"
                    && url.scheme() == "http",
                "vsock requires a local loopback Forge server and Linux Cocoon"
            );
            Some(url.port_or_known_default().context("missing Forge port")?)
        } else {
            None
        };
        let guest_exec = env::var_os("FORGED_RUNNER_GUEST_EXEC").map(PathBuf::from);
        if let Some(path) = &guest_exec {
            ensure!(
                mode == "cocoon" && os == "linux" && path.is_absolute(),
                "guest launcher requires Linux Cocoon and an absolute path"
            );
        }
        Ok(Self {
            guest_exec,
            api_port,
            target: format!("{mode},{os},{arch}"),
            os,
            arch,
            backend,
        })
    }

    pub fn trusted_repo(&self) -> Option<i64> {
        match &self.backend {
            Backend::Shell(id) | Backend::Ssh(id, _) => Some(*id),
            Backend::Cocoon { .. } => None,
        }
    }

    pub fn cache_scope(&self) -> String {
        match &self.backend {
            Backend::Cocoon { template, .. } => format!("{}:{template}", self.target),
            Backend::Ssh(_, client) => format!("{}:{}", self.target, client.host),
            Backend::Shell(_) => self.target.clone(),
        }
    }

    pub fn local(&self) -> bool {
        matches!(self.backend, Backend::Shell(_))
    }
    pub fn isolated(&self) -> bool {
        matches!(self.backend, Backend::Cocoon { .. })
    }
    pub fn budget(&self, work: &Path) -> Result<Option<VmBudget>> {
        match &self.backend {
            Backend::Cocoon { spec, .. } => VmBudget::new(work, *spec).map(Some),
            _ => Ok(None),
        }
    }
    pub fn serial(&self) -> bool {
        !matches!(self.backend, Backend::Cocoon { mac: None, .. })
    }

    pub fn validate(&self, job: &Job) -> Result<()> {
        ensure!(
            job.execution_target == self.target
                && self
                    .target
                    .split(',')
                    .chain(["self-hosted"])
                    .all(|s| job.labels.iter().any(|v| v == s)),
            "execution target was not authorized by the server"
        );
        if let Some(repo) = self.trusted_repo() {
            ensure!(
                job.repo_id == repo && job.trigger == "push",
                "untrusted host execution request"
            );
        }
        Ok(())
    }

    pub fn check_plan(&self, plan: &Plan) -> Result<()> {
        ensure!(
            plan.services.is_empty(),
            "service containers require a container executor"
        );
        for step in &plan.steps {
            if self.os == "windows" {
                ensure!(
                    matches!(step.shell.as_str(), "" | "pwsh"),
                    "Windows steps require pwsh"
                );
            } else {
                ensure!(
                    matches!(step.shell.as_str(), "" | "sh" | "bash"),
                    "Unix steps require sh or bash"
                );
            }
        }
        Ok(())
    }

    fn guest<'a>(&'a self, owner: &str, scope: &str) -> Guest<'a> {
        let name = format!("{}{scope}", prefix(owner));
        let root = if self.os == "windows" {
            format!("C:/ForgeJobs/{name}")
        } else {
            format!("/tmp/{name}")
        };
        Guest {
            bridge: tokio::task::JoinSet::new(),
            platform: self,
            name,
            root,
        }
    }

    pub async fn recover(&self, owner: &str) -> Result<()> {
        match &self.backend {
            Backend::Cocoon { cli, .. } => {
                for name in owned(cli, owner).await? {
                    control(vm_command(cli).args(["rm", "--force", &name])).await?;
                }
            }
            Backend::Ssh(..) => {
                let guest = self.guest(owner, "probe");
                guest.probe().await?;
                let key = prefix(owner);
                let unix = format!(
                    r#"for dir in /tmp/{key}*; do
                    [ -d "$dir" ] || continue
                    id=$(basename "$dir")
                    printf '%s\n' "$id" | grep -Eq '^{key}[0-9a-f]{{32}}$' && rm -rf -- "$dir"
                done
                exit 0"#
                );
                let windows = format!(
                    r#"if (Test-Path 'C:/ForgeJobs') {{ Get-ChildItem -Directory -LiteralPath 'C:/ForgeJobs' | Where-Object {{ $_.Name -cmatch '^{key}[0-9a-f]{{32}}$' }} | Remove-Item -Recurse -Force }}"#
                );
                control(&mut guest.control(&unix, &windows)).await?;
            }
            Backend::Shell(_) => {}
        }
        Ok(())
    }

    pub async fn cleanup(&self, owner: &str, scope: &str) -> Result<()> {
        let guest = self.guest(owner, scope);
        match &self.backend {
            Backend::Cocoon { cli, .. } => {
                if let Err(e) = control(vm_command(cli).args(["rm", "--force", &guest.name])).await
                    && owned(cli, owner).await?.contains(&guest.name)
                {
                    return Err(e);
                }
            }
            Backend::Ssh(..) => {
                let root = &guest.root;
                let unix = format!("rm -rf -- '{root}'");
                let windows = format!(
                    "if(Test-Path -LiteralPath '{root}'){{Remove-Item -LiteralPath '{root}' -Recurse -Force}}"
                );
                let mut cmd = guest.control(&unix, &windows);
                control(&mut cmd).await?;
            }
            Backend::Shell(_) => {}
        }
        Ok(())
    }

    pub async fn prepare(&self, owner: &str, scope: &str) -> Result<Guest<'_>> {
        let mut guest = self.guest(owner, scope);
        if let Backend::Cocoon {
            cli,
            template,
            mac,
            spec,
        } = &self.backend
        {
            let mut cmd = vm_command(cli);
            cmd.args(["clone", "--name", &guest.name]);
            if let Some(ssh) = mac {
                cmd.args([
                    "--cpus",
                    &spec.cpu.to_string(),
                    "--memory",
                    &spec.memory.to_string(),
                    "--net",
                    "user",
                    "--ssh-port",
                    &ssh.port.context("missing macOS SSH port")?.to_string(),
                ]);
            }
            control(cmd.arg(template))
                .await
                .context("clone Cocoon template")?;
            if let Some(port) = self.api_port {
                let mut path = machines(cli)
                    .await?
                    .into_iter()
                    .find(|(name, _)| name == &guest.name)
                    .and_then(|(_, socket)| socket)
                    .context("missing Cocoon vsock")?
                    .into_os_string();
                path.push(format!("_{port}"));
                let listener = tokio::net::UnixListener::bind(Path::new(&path))?;
                guest.bridge.spawn(forward_api(listener, port));
            }
            if mac.is_some() {
                control(vm_command(cli).args(["start", &guest.name]))
                    .await
                    .context("start macOS clone")?;
            }
        }
        let mut delay = Duration::from_millis(250);
        loop {
            match guest.probe().await {
                Ok(()) => break,
                Err(e) if !self.isolated() => return Err(e),
                Err(_) => {
                    sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(5));
                }
            }
        }
        if self.isolated() && guest.windows() {
            let now = std::time::UNIX_EPOCH.elapsed()?.as_millis();
            control(&mut guest.powershell(&format!(
                r#"$hostTime = [DateTimeOffset]::FromUnixTimeMilliseconds({now})
if ([Math]::Abs(([DateTimeOffset]::UtcNow - $hostTime).TotalSeconds) -gt 5) {{
    Set-Date -Date $hostTime.LocalDateTime | Out-Null
}}"#
            )))
            .await
            .context("synchronize Windows snapshot clock")?;
        }
        let root = &guest.root;
        let unix = format!("umask 077 && mkdir '{root}' && mkdir '{root}/home'");
        let windows = format!(
            "New-Item -ItemType Directory -Path '{root}' | Out-Null; New-Item -ItemType Directory -Path '{root}/home' | Out-Null"
        );
        control(&mut guest.control(&unix, &windows)).await?;
        Ok(guest)
    }
}

async fn forward_api(listener: tokio::net::UnixListener, port: u16) -> std::io::Result<()> {
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = connections.join_next(), if !connections.is_empty() => {}
            result = listener.accept(), if connections.len() < 12 => {
                let (mut guest,_) = result?;
                connections.spawn(async move {
                    let _ = timeout(Duration::from_secs(600), async {
                        let mut server = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST,port)).await?;
                        tokio::io::copy_bidirectional(&mut guest, &mut server).await
                    }).await;
                });
            }
        }
    }
}

pub(super) struct Guest<'a> {
    pub platform: &'a Platform,
    bridge: tokio::task::JoinSet<std::io::Result<()>>,
    name: String,
    pub root: String,
}

fn encoded_command(script: &str) -> String {
    STANDARD.encode(
        format!("$ErrorActionPreference='Stop'; {script}")
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    )
}

impl Guest<'_> {
    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = match &self.platform.backend {
            Backend::Cocoon { cli, mac: None, .. } => {
                let mut cmd = vm_command(cli);
                cmd.args(["exec", "-i", &self.name, "--"]);
                if let Some(exec) = &self.platform.guest_exec {
                    cmd.arg(exec);
                }
                cmd.args(args);
                cmd
            }
            Backend::Ssh(_, ssh) | Backend::Cocoon { mac: Some(ssh), .. } => {
                let mut cmd = ssh.command();
                if self.windows() {
                    cmd.arg(args.join(" "));
                } else {
                    cmd.arg(
                        args.iter()
                            .map(|a| crate::actions::shell_quote(a))
                            .collect::<Vec<_>>()
                            .join(" "),
                    );
                }
                cmd
            }
            Backend::Shell(_) => unreachable!(),
        };
        cmd.kill_on_drop(true);
        cmd
    }

    pub fn windows(&self) -> bool {
        self.platform.os == "windows"
    }
    fn powershell(&self, script: &str) -> Command {
        self.command(&[
            "pwsh",
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
            &encoded_command(script),
        ])
    }
    fn control(&self, unix: &str, windows: &str) -> Command {
        if self.windows() {
            self.powershell(windows)
        } else {
            self.command(&["sh", "-ec", unix])
        }
    }

    async fn probe(&self) -> Result<()> {
        let os = if self.platform.os == "macos" {
            "Darwin"
        } else {
            "Linux"
        };
        let arch = if self.platform.arch == "amd64" {
            "x86_64"
        } else {
            "arm64|aarch64"
        };
        let windows_arch = if self.platform.arch == "amd64" {
            "X64"
        } else {
            "Arm64"
        };
        let unix = format!(
            r#"test "$(uname -s)" = {os} && command -v tar && case "$(uname -m)" in {arch}) exit 0;; *) exit 1;; esac"#
        );
        let windows = format!(
            r#"if (!$IsWindows -or $PSVersionTable.PSVersion -lt [version]'7.4' -or
[Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() -ne '{windows_arch}') {{exit 1}}
Get-Command tar.exe | Out-Null"#
        );
        let mut cmd = self.control(&unix, &windows);
        let status = timeout(
            Duration::from_secs(10),
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
        )
        .await??;
        ensure!(
            status.success(),
            "guest unavailable or incompatible OS, architecture or tools"
        );
        Ok(())
    }

    pub async fn upload(&self, path: &Path) -> Result<()> {
        let cmd = self.command(&[
            if self.windows() { "tar.exe" } else { "tar" },
            "-xf",
            "-",
            "-C",
            &self.root,
        ]);
        crate::kubernetes::upload_checkout(cmd, path).await
    }

    pub fn home(&self, cache: Option<&crate::cache::Cache>) -> String {
        match cache {
            Some(cache) => format!("{}/checkout/{}", self.root, cache.home_name()),
            None => format!("{}/home", self.root),
        }
    }

    pub async fn run_step(
        &self,
        directory: &Path,
        shell: &str,
        script: &str,
        env: &Values,
        logger: &mut JobLogger<'_>,
    ) -> Result<i32> {
        let path = Path::new(&self.root).join("checkout").join(directory);
        let (command, input) = if self.windows() {
            let quote = |s: &str| s.replace('\'', "''");
            let mut input = format!(
                "$ErrorActionPreference='Stop'\nSet-Location -LiteralPath '{}'\n",
                quote(&path.to_string_lossy())
            );
            for (key, value) in env {
                input.push_str(&format!("$env:{key}='{}'\n", quote(value)));
            }
            input.push_str(script);
            let cmd=self.powershell(r#"$text=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String([Console]::In.ReadToEnd()))
$PSNativeCommandUseErrorActionPreference=$true
& ([scriptblock]::Create($text))
if ($null -ne $LASTEXITCODE) {exit $LASTEXITCODE}"#);
            (cmd, STANDARD.encode(input))
        } else {
            (
                self.command(&[shell, "-eu", "-s"]),
                steps::container_script(Some(&path), env, script),
            )
        };
        steps::process_step(command, &input, logger, false).await
    }
}

impl Guest<'_> {
    pub async fn collect_artifact(&self, path: &str) -> Result<tokio::fs::File> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let path = format!("{}/checkout/{path}", self.root);
        let archive = format!("{}/artifact.tgz", self.root);
        let pack = self.control(
            &format!(
                r#"p={}
out={}
if test -d "$p"; then tar -czf "$out" -C "$p" .; else
    test -f "$p"
    tar -czf "$out" -C "$(dirname "$p")" "./$(basename "$p")"
fi
stat -f %z "$out"
shasum -a 256 "$out" | cut -d ' ' -f1"#,
                crate::actions::shell_quote(&path),
                crate::actions::shell_quote(&archive)
            ),
            &format!(
                r#"$item=Get-Item -LiteralPath '{}'
$tmp='{archive}'
if ($item.PSIsContainer) {{tar.exe -czf $tmp -C $item.FullName .}}
else {{tar.exe -czf $tmp -C $item.DirectoryName ('./'+$item.Name)}}
if ($LASTEXITCODE) {{throw 'artifact pack failed'}}
[Console]::WriteLine((Get-Item -LiteralPath $tmp).Length)
[Console]::WriteLine((Get-FileHash -LiteralPath $tmp -Algorithm SHA256).Hash)"#,
                path.replace('\'', "''")
            ),
        );
        let mut info = tokio::fs::File::from_std(
            steps::download(pack, "", 256)
                .await
                .context("pack guest artifact")?,
        );
        info.rewind().await?;
        let mut manifest = String::new();
        info.read_to_string(&mut manifest).await?;
        let mut fields = manifest.split_whitespace();
        let size = fields
            .next()
            .context("missing artifact size")?
            .parse::<u64>()?;
        let digest = fields.next().context("missing artifact digest")?;
        ensure!(fields.next().is_none(), "invalid artifact metadata");
        steps::verified_download(size, digest, Duration::from_secs(30), |offset| {
            self.control(
                &format!("exec tail -c +{} '{}'", offset + 1, archive),
                &format!(
                    r#"$file=[IO.File]::OpenRead('{archive}')
try {{
    $file.Position={offset}
    $stream=[Console]::OpenStandardOutput()
    $file.CopyTo($stream,32768)
    $stream.Flush()
}} finally {{$file.Dispose()}}"#
                ),
            )
        })
        .await
    }

    pub async fn manifest(&self, path: &str, limit: u64) -> Result<Vec<u8>> {
        use tokio::io::AsyncReadExt;
        ensure!(
            self.platform.isolated() && !path.contains(['\\', ':']),
            "signing requires a relative path on isolated Cocoon"
        );
        let manifest_path = format!("{}/checkout/{path}/SHA256SUMS", self.root);
        let mut command = if self.windows() {
            self.powershell(&format!(
                r#"$ErrorActionPreference='Stop'
$file=[IO.File]::OpenRead('{}')
try {{
  if ($file.Length -gt {limit}) {{throw 'oversized checksum manifest'}}
  $file.CopyTo([Console]::OpenStandardOutput())
}} finally {{$file.Dispose()}}"#,
                manifest_path.replace('\'', "''")
            ))
        } else {
            self.command(&["cat", &manifest_path])
        };
        let mut child = command.stdout(Stdio::piped()).spawn()?;
        let mut manifest = Vec::new();
        child
            .stdout
            .take()
            .context("missing guest stdout")?
            .take(limit + 1)
            .read_to_end(&mut manifest)
            .await?;
        ensure!(
            manifest.len() as u64 <= limit && child.wait().await?.success(),
            "cannot read guest manifest"
        );
        Ok(manifest)
    }

    pub fn unix_cache(&self) -> Command {
        self.command(&["sh", "-eu", "-s"])
    }
    pub fn windows_cache(&self) -> Command {
        self.powershell(&format!(r#"Set-Location -LiteralPath '{}'
$files = ConvertFrom-Json -InputObject ([Console]::In.ReadToEnd()) -NoEnumerate
if ($null -eq $files) {{
    $files = @(Get-ChildItem -Force -LiteralPath checkout | Where-Object {{ $_.Name -ne '.git' -and $_.Name -notlike '.forge-cache-home-*' }} | ForEach-Object {{ 'checkout/' + $_.Name }})
}}
$p = [Diagnostics.ProcessStartInfo]::new()
$p.FileName = (Get-Command tar.exe -CommandType Application | Select-Object -First 1).Source
$p.WorkingDirectory = $PWD.Path
$p.UseShellExecute = $false
$p.RedirectStandardOutput = $true
$p.ArgumentList.Add('-cf')
$p.ArgumentList.Add('-')
foreach ($f in $files) {{ if (Test-Path -LiteralPath $f) {{ $p.ArgumentList.Add($f) }} }}
if ($p.ArgumentList.Count -eq 2) {{exit 0}}
$t = [Diagnostics.Process]::Start($p)
$t.StandardOutput.BaseStream.CopyTo([Console]::OpenStandardOutput())
$t.WaitForExit()
exit $t.ExitCode"#,self.root))
    }
}
