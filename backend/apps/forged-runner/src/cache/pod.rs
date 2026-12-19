use std::process::Stdio;

use super::*;
use crate::{actions::shell_quote, kubernetes::KubernetesExecutor};
use tokio::{io::AsyncReadExt, process::Command};

#[derive(Clone, Copy)]
pub(crate) enum Pod<'a> {
    Kubernetes(&'a KubernetesExecutor, &'a str),
    Guest(&'a crate::platform::Guest<'a>),
}

impl Pod<'_> {
    pub(super) async fn arch(self) -> Result<String> {
        let (kube, pod) = match self {
            Self::Guest(g) => return Ok(g.platform.arch.clone()),
            Self::Kubernetes(k, p) => (k, p),
        };
        let mut child = kube
            .exec(pod)
            .args(["uname", "-m"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut value = String::new();
        child
            .stdout
            .take()
            .context("no architecture output")?
            .take(65)
            .read_to_string(&mut value)
            .await?;
        ensure!(
            value.len() <= 64 && child.wait().await?.success(),
            "cannot read Kubernetes job architecture"
        );
        let arch = value.trim();
        ensure!(
            !arch.is_empty() && arch.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "invalid job architecture"
        );
        Ok(arch.into())
    }

    pub(super) async fn upload(self, path: &Path) -> Result<()> {
        match self {
            Self::Guest(g) => g.upload(path).await,
            Self::Kubernetes(k, p) => k.upload(p, path).await,
        }
    }
}

impl Cache {
    pub(crate) fn pod_home(&self) -> String {
        format!("/workspace/checkout/{}", self.home)
    }

    pub(super) fn staging(&self) -> Result<tempfile::TempDir> {
        let parent = self.workspace.parent().context("missing job directory")?;
        let stage = tempfile::Builder::new()
            .prefix("cache-")
            .tempdir_in(parent)?;
        std::fs::create_dir(stage.path().join(&self.home))?;
        Ok(stage)
    }

    // The Pod must be deleted before the success report. Stage only the cache
    // paths here, and let the normal post-success uploader publish them.
    pub(crate) async fn capture(&mut self, pod: Pod<'_>, budget: Duration) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let pending = std::mem::take(&mut self.pending);
        let targets = pending
            .iter()
            .flat_map(|request| request.paths.iter().cloned())
            .collect();
        ensure!(
            !budget.is_zero(),
            "insufficient job time for cache transfer"
        );
        let stage = timeout(budget.min(MOTION_LIMIT), self.snapshot(pod, Some(targets)))
            .await
            .context("Kubernetes cache snapshot timed out")??;
        self.workspace = stage.keep();
        self.pending = pending;
        Ok(())
    }

    pub(super) async fn snapshot(
        &self,
        pod: Pod<'_>,
        targets: Option<BTreeSet<String>>,
    ) -> Result<tempfile::TempDir> {
        let (command, script) = match pod {
            Pod::Kubernetes(k, p) => {
                let mut cmd = k.exec(p);
                cmd.args(["sh", "-eu", "-s"]);
                (cmd, snapshot_script(&self.home, targets.as_ref())?)
            }
            Pod::Guest(g) if g.windows() => {
                let paths = targets
                    .as_ref()
                    .map(|set| {
                        set.iter()
                            .filter(|path| !ancestors(path).any(|p| set.contains(p)))
                            .map(|path| {
                                let (volume, relative) =
                                    path.split_once('/').context("invalid cache path")?;
                                Ok(if volume == "home" {
                                    format!("checkout/{}/{relative}", self.home)
                                } else {
                                    format!("checkout/{relative}")
                                })
                            })
                            .collect::<Result<Vec<_>>>()
                    })
                    .transpose()?;
                (g.windows_cache(), serde_json::to_string(&paths)?)
            }
            Pod::Guest(g) => (
                g.unix_cache(),
                format!(
                    "cd '{}'\n{}",
                    g.root,
                    snapshot_script(&self.home, targets.as_ref())?
                ),
            ),
        };
        let file = download(command, &script, MAX_TAR).await?;
        let stage = self.staging()?;
        let home = self.home.clone();
        blocking(move |cancel| {
            extract(file, stage.path(), &home, targets.as_ref(), &cancel)?;
            Ok(stage)
        })
        .await
    }
}

fn snapshot_script(home: &str, targets: Option<&BTreeSet<String>>) -> Result<String> {
    let mut script = String::from("set --\n");
    if let Some(targets) = targets {
        for target in targets {
            if ancestors(target).any(|ancestor| targets.contains(ancestor)) {
                continue;
            }
            let (volume, path) = target.split_once('/').context("invalid cache path")?;
            let path = match volume {
                "home" => format!("checkout/{home}/{path}"),
                "work" => format!("checkout/{path}"),
                _ => bail!("invalid cache volume"),
            };
            script.push_str(&format!(
                "p={}\nif [ -e \"$p\" ]; then set -- \"$@\" \"$p\"; fi\n",
                shell_quote(&path)
            ));
            ensure!(script.len() <= 1 << 20, "cache path list too large");
        }
    } else {
        // Evaluate hashFiles against the live checkout, including files made by
        // preceding steps. Never request the repository database or cache home.
        script.push_str(
            r#"for p in checkout/* checkout/.[!.]* checkout/..?*; do
  case "$p" in checkout/.git|checkout/.forge-cache-home-*) continue;; esac
  if [ -e "$p" ]; then set -- "$@" "$p"; fi
done
"#,
        );
    }
    script.push_str("if [ \"$#\" -gt 0 ]; then exec tar -cf - \"$@\"; fi\n");
    Ok(script)
}

fn ancestors(name: &str) -> impl Iterator<Item = &str> {
    name.match_indices('/').map(|(index, _)| &name[..index])
}

async fn download(mut command: Command, input: &str, limit: u64) -> Result<File> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("start Kubernetes cache transfer")?;
    let mut stdin = child.stdin.take().context("no cache stdin")?;
    let mut stdout = child
        .stdout
        .take()
        .context("no cache stdout")?
        .take(limit + 1);
    let mut file = tokio::fs::File::from_std(tempfile::tempfile()?);
    let send = async move {
        stdin.write_all(input.as_bytes()).await?;
        Ok::<_, anyhow::Error>(())
    };
    let receive = async {
        let bytes = tokio::io::copy(&mut stdout, &mut file).await?;
        ensure!(
            bytes <= limit,
            "Kubernetes cache transfer exceeds its size limit"
        );
        file.flush().await?;
        Ok::<_, anyhow::Error>(())
    };
    let wait = async {
        ensure!(
            child.wait().await?.success(),
            "Kubernetes cache transfer failed"
        );
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(send, receive, wait)?;
    Ok(file.into_std().await)
}

// Pod output is untrusted. Extract into a fresh capability-scoped directory
// only, never into the checkout. Raw iteration bounds long-name metadata
// before reading it, and avoids sparse-file expansion and symlink traversal.
fn extract(
    mut file: File,
    workspace: &Path,
    home: &str,
    targets: Option<&BTreeSet<String>>,
    cancel: &CancellationToken,
) -> Result<()> {
    let length = file.metadata()?.len();
    if length == 0 {
        return Ok(());
    }
    ensure!(
        (1024..=MAX_TAR).contains(&length) && length.is_multiple_of(512),
        "invalid Kubernetes cache archive size"
    );
    file.seek(SeekFrom::End(-1024))?;
    let mut end = [0; 1024];
    file.read_exact(&mut end)?;
    ensure!(
        end.iter().all(|b| *b == 0),
        "incomplete Kubernetes cache archive"
    );
    file.rewind()?;
    let root = Dir::open_ambient_dir(workspace, ambient_authority())?;
    let mut archive = tar::Archive::new(CancelReader(cancel, file).take(MAX_TAR + 1));
    let mut remaining = MAX_EXPANDED;
    let mut long_name = None;
    for (index, entry) in archive.entries()?.raw(true).enumerate() {
        let mut entry = entry?;
        ensure!(
            index < MAX_ENTRIES && entry.size() <= remaining,
            "Kubernetes cache exceeds file count or size limit"
        );
        remaining -= entry.size();
        let kind = entry.header().entry_type();
        if kind.is_gnu_longname() || kind.is_pax_local_extensions() {
            ensure!(
                long_name.is_none() && entry.size() <= 16_384,
                "invalid cache path metadata"
            );
            let mut data = Vec::new();
            entry.read_to_end(&mut data)?;
            if kind.is_gnu_longname() {
                long_name = Some(
                    std::str::from_utf8(&data)?
                        .trim_end_matches('\0')
                        .to_owned(),
                );
            } else {
                for field in tar::PaxExtensions::new(&data) {
                    let field = field?;
                    if field.key_bytes() == b"path" {
                        long_name = Some(field.value()?.to_owned());
                    }
                }
            }
            continue;
        }
        let name = match long_name.take() {
            Some(name) => name,
            None => std::str::from_utf8(&entry.path_bytes())?.to_owned(),
        };
        if !kind.is_file() && !kind.is_dir() {
            continue;
        }
        let Some(path) = name.trim_end_matches('/').strip_prefix("checkout/") else {
            bail!("cache file is outside the checkout");
        };
        let (volume_name, relative) = match path.split_once('/') {
            Some((prefix, rest)) if prefix == home => ("home", rest),
            _ => ("work", path),
        };
        ensure!(valid_path(relative), "invalid Kubernetes cache member");
        let member = format!("{volume_name}/{relative}");
        if let Some(targets) = targets {
            ensure!(
                targets.contains(&member) || ancestors(&member).any(|a| targets.contains(a)),
                "file outside requested cache paths"
            );
        } else {
            ensure!(volume_name == "work", "unexpected job home in hashFiles");
        }
        let base = volume(&root, home, volume_name)?;
        if kind.is_dir() {
            open_parent(&base, relative, true)?;
        } else {
            let (parent, name) = archive_member(relative);
            let dir = open_parent(&base, parent, true)?;
            let mut content = dir.open_with(
                name,
                OpenOptions::new().write(true).create_new(true).mode(0o600),
            )?;
            let length = entry.size();
            ensure!(
                io::copy(&mut entry, &mut content)? == length,
                "incomplete cache member"
            );
            content.set_permissions(Permissions::from_mode(entry.header().mode()? & 0o777))?;
        }
    }
    ensure!(long_name.is_none(), "incomplete cache path metadata");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const HOME: &str = ".forge-cache-home-a";

    fn shell(path: &Path) -> Command {
        let mut command = Command::new("/bin/sh");
        command
            .current_dir(path)
            .args(["-eu", "-s"])
            .env("COPYFILE_DISABLE", "1");
        command
    }

    #[tokio::test]
    async fn live_snapshot_round_trips_home_and_checkout_through_cache_engine() -> Result<()> {
        let source = tempfile::tempdir()?;
        let checkout = source.path().join("checkout");
        let home = checkout.join(HOME);
        let name = "目录's $(false)";
        fs::create_dir_all(home.join("packages"))?;
        fs::create_dir_all(checkout.join(name))?;
        fs::create_dir(checkout.join(".git"))?;
        fs::write(checkout.join(".git/HEAD"), "skip")?;
        fs::write(checkout.join("new.lock"), "generated")?;
        fs::write(home.join("packages/file"), "cached")?;
        fs::write(checkout.join(name).join("index"), "data")?;
        std::os::unix::fs::symlink("../../.git/HEAD", checkout.join(name).join("link"))?;
        let cancel = CancellationToken::new();
        let snapshot = tempfile::tempdir()?;
        let full = download(shell(source.path()), &snapshot_script(HOME, None)?, MAX_TAR).await?;
        extract(full, snapshot.path(), HOME, None, &cancel)?;
        assert!(!snapshot.path().join(".git").exists());
        assert!(!snapshot.path().join(HOME).exists());
        let request = build_request(
            snapshot.path(),
            "image",
            &Values::from([
                (
                    "key".into(),
                    "${{ runner.arch }}-${{ hashFiles('*.lock') }}".into(),
                ),
                (
                    "path".into(),
                    format!("{name}\n{name}/index\n~/packages\nabsent"),
                ),
            ]),
            "linux",
            "aarch64",
            &cancel,
        )?;
        assert_eq!(
            request.key,
            format!(
                "ARM64-{}",
                hex::encode(Sha256::digest(Sha256::digest("generated")))
            )
        );
        let targets = request.paths.iter().cloned().collect();
        let script = snapshot_script(HOME, Some(&targets))?;
        let data = download(shell(source.path()), &script, MAX_TAR).await?;
        let stage = tempfile::tempdir()?;
        fs::create_dir(stage.path().join(HOME))?;
        extract(data, stage.path(), HOME, Some(&targets), &cancel)?;
        assert!(!stage.path().join("new.lock").exists());
        assert!(
            stage
                .path()
                .join(name)
                .join("link")
                .symlink_metadata()
                .is_err()
        );
        let packed = pack(stage.path(), HOME, &request.paths, &cancel)?.context("empty cache")?;
        let restore = tempfile::tempdir()?;
        fs::create_dir(restore.path().join(HOME))?;
        unpack(packed, restore.path(), HOME, &request.paths, &cancel)?;
        assert_eq!(
            fs::read_to_string(restore.path().join(name).join("index"))?,
            "data"
        );
        assert_eq!(
            fs::read_to_string(restore.path().join(HOME).join("packages/file"))?,
            "cached"
        );
        Ok(())
    }

    #[tokio::test]
    async fn rejects_excess_unrequested_or_incomplete_downloads() -> Result<()> {
        let root = tempfile::tempdir()?;
        let transfer = |input| download(shell(root.path()), input, 1024);
        assert!(transfer("exit 4\n").await.is_err());
        let excess = transfer("exec yes x\n");
        assert!(timeout(Duration::from_secs(3), excess).await?.is_err());
        let targets = BTreeSet::from(["work/cache".to_owned()]);
        let truncated = transfer("printf truncated\n").await?;
        assert!(
            extract(
                truncated,
                root.path(),
                HOME,
                Some(&targets),
                &CancellationToken::new()
            )
            .is_err()
        );
        for path in [
            "outside",
            "checkout/other",
            "checkout/.git/config",
            "checkout/cache/.git/config",
        ] {
            let mut archive = tar::Builder::new(tempfile::tempfile()?);
            let mut header = tar::Header::new_gnu();
            header.set_size(1);
            header.set_mode(0o600);
            archive.append_data(&mut header, path, "x".as_bytes())?;
            assert!(
                extract(
                    archive.into_inner()?,
                    root.path(),
                    HOME,
                    Some(&targets),
                    &CancellationToken::new()
                )
                .is_err()
            );
        }
        Ok(())
    }
}
