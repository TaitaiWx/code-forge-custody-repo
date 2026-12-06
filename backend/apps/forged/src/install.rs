use std::path::PathBuf;

use anyhow::Result;
use clap::Args;

#[derive(Args)]
pub(crate) struct Options {
    /// System account that runs Forge.
    #[arg(long, default_value = "forged")]
    user: String,
    /// Absolute destination for the Forge binary.
    #[arg(long, default_value = "/usr/local/bin/forged")]
    binary: PathBuf,
    /// Skip the installation prompt.
    #[arg(long, action = clap::ArgAction::Set, num_args = 0..=1, require_equals = true, default_value_t = false, default_missing_value = "true")]
    yes: bool,
}

pub(crate) fn run(options: Options, data_dir: PathBuf) -> Result<()> {
    #[cfg(unix)]
    {
        anyhow::ensure!(
            cfg!(target_os = "linux"),
            "systemd installation requires Linux; use forged serve on this host"
        );
        linux::install(options, data_dir)
    }
    #[cfg(not(unix))]
    {
        let Options {
            user: _,
            binary: _,
            yes: _,
        } = options;
        drop(data_dir);
        anyhow::bail!("systemd installation requires Linux; use forged serve on this host");
    }
}

#[cfg(unix)]
mod linux {
    use std::{
        fs::{self, DirBuilder, File, Permissions},
        io::{self, IsTerminal, Write},
        os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, chown},
        path::{Component, Path},
        process::{Command, Output},
    };

    use anyhow::{Context, Result, ensure};
    use tempfile::NamedTempFile;

    use super::{Options, PathBuf};

    const UNIT: &str = include_str!("../../../../resources/systemd/forged.service");
    const UNIT_PATH: &str = "/etc/systemd/system/forged.service";
    const SYSTEMCTL: &str = "/usr/bin/systemctl";
    const ID: &str = "/usr/bin/id";

    pub(super) fn install(options: Options, data_dir: PathBuf) -> Result<()> {
        // SAFETY: geteuid reads the effective UID of the current process.
        ensure!(
            unsafe { libc::geteuid() } == 0,
            "run with root privileges to install the systemd service"
        );
        ensure!(
            crate::http::has_frontend(),
            "this Forge binary is missing the embedded web bundle"
        );
        let executable = std::env::current_exe().context("resolve the current Forge binary")?;
        let binary = unit_path(&options.binary)?;
        let data = unit_path(&data_dir)?;
        ensure!(
            options.user.len() <= 32
                && options
                    .user
                    .as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
                && options
                    .user
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
            "invalid Forge service account name"
        );
        command(SYSTEMCTL, &["show", "--property=Version", "--value"])?;
        let service = Command::new(SYSTEMCTL)
            .args(["is-active", "forged.service"])
            .output()?;
        ensure!(
            matches!(
                std::str::from_utf8(&service.stdout)?.trim(),
                "inactive" | "failed" | "unknown"
            ),
            "stop forged.service before installing or upgrading its executable"
        );

        println!(
            "Install {} and configure forged.service to run as {} using {}.",
            options.binary.display(),
            options.user,
            data_dir.display()
        );
        if !options.yes {
            ensure!(
                io::stdin().is_terminal(),
                "use --yes for non-interactive installation"
            );
            print!("Proceed? [y/N] ");
            io::stdout().flush()?;
            let mut confirmation = String::new();
            io::stdin().read_line(&mut confirmation)?;
            ensure!(
                confirmation.trim().eq_ignore_ascii_case("y"),
                "installation cancelled"
            );
        }

        let unit_dest = Path::new(UNIT_PATH);
        let binary_parent = options
            .binary
            .parent()
            .context("binary path has no parent")?;
        let data_parent = data_dir.parent().context("data directory has no parent")?;
        let unit_parent = unit_dest.parent().context("service unit has no parent")?;
        ensure!(
            options.binary != unit_dest && !options.binary.starts_with(&data_dir),
            "the systemd executable must be outside the data directory"
        );

        secure_directory(binary_parent)?;
        secure_directory(data_parent)?;
        secure_directory(unit_parent)?;
        let (uid, gid) = service_account(&options.user, data)?;
        prepare_data_directory(&data_dir, uid, gid)?;

        let unit = UNIT
            .lines()
            .map(|line| match line {
                "ExecStart=/usr/local/bin/forged serve" => {
                    format!("ExecStart={binary} --data-dir={data} serve --migrate")
                }
                "User=forged" => format!("User={}", options.user),
                "Group=forged" => format!("Group={gid}"),
                "WorkingDirectory=/var/lib/forged" => format!("WorkingDirectory={data}"),
                "ReadWritePaths=/var/lib/forged" => format!("ReadWritePaths={data}"),
                "Environment=FORGED_DATA_DIR=/var/lib/forged" => {
                    format!("Environment=FORGED_DATA_DIR={data}")
                }
                line => line.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n");
        atomic_install(&options.binary, File::open(executable)?, 0o755)
            .context("install Forge executable")?;
        atomic_install(unit_dest, format!("{unit}\n").as_bytes(), 0o644)
            .context("install forged.service")?;

        command(SYSTEMCTL, &["daemon-reload"])?;
        command(SYSTEMCTL, &["enable", "forged.service"])?;
        println!("Enabled forged.service. Start it with systemctl start forged.");
        Ok(())
    }

    fn unit_path(path: &Path) -> Result<&str> {
        let value = path.to_str().context("installation path must be UTF-8")?;
        ensure!(
            path.is_absolute()
                && path.parent().is_some()
                && path
                    .components()
                    .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
                && value.bytes().all(|byte| byte.is_ascii_alphanumeric()
                    || matches!(byte, b'/' | b'.' | b'_' | b'-')),
            "installation path must be an absolute systemd path without spaces or special characters"
        );
        Ok(value)
    }

    /// Every parent used for root-owned replacement must be controlled by root.
    fn secure_directory(path: &Path) -> Result<()> {
        let parents: Vec<_> = path.ancestors().collect();
        for dir in parents.into_iter().rev() {
            if !dir.exists() {
                DirBuilder::new().mode(0o755).create(dir)?;
            }
            let metadata = fs::symlink_metadata(dir)?;
            ensure!(
                metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0,
                "{} must be a root-owned directory without group or public write access",
                dir.display()
            );
        }
        Ok(())
    }

    fn service_account(user: &str, data: &str) -> Result<(u32, u32)> {
        let lookup = Command::new(ID).args(["-u", user]).output()?;
        if !lookup.status.success() {
            command(
                "/usr/sbin/useradd",
                &[
                    "--system",
                    "--user-group",
                    "--no-create-home",
                    "--home-dir",
                    data,
                    "--shell",
                    "/usr/sbin/nologin",
                    user,
                ],
            )?;
        }
        let uid = account_number(command(ID, &["-u", user])?)?;
        let gid = account_number(command(ID, &["-g", user])?)?;
        ensure!(
            uid > 0 && gid > 0,
            "Forge must run as an unprivileged account"
        );
        Ok((uid, gid))
    }

    fn account_number(output: Output) -> Result<u32> {
        std::str::from_utf8(&output.stdout)?
            .trim()
            .parse()
            .context("read the service account UID or GID")
    }

    fn prepare_data_directory(path: &Path, uid: u32, gid: u32) -> Result<()> {
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                ensure!(
                    metadata.is_dir() && metadata.mode() & 0o022 == 0,
                    "unsafe Forge data directory {}",
                    path.display()
                );
                if metadata.uid() == uid {
                    return Ok(());
                }
                ensure!(
                    metadata.uid() == 0 && path.read_dir()?.next().is_none(),
                    "set the owner of the existing Forge data directory before installing"
                );
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                DirBuilder::new().mode(0o700).create(path)?;
            }
            Err(error) => return Err(error.into()),
        }
        fs::set_permissions(path, Permissions::from_mode(0o700))?;
        chown(path, Some(uid), Some(gid)).context("assign ownership of the Forge data directory")
    }

    fn atomic_install(dest: &Path, mut input: impl io::Read, mode: u32) -> Result<()> {
        let dir = dest.parent().context("installation target has no parent")?;
        let mut file = NamedTempFile::new_in(dir)?;
        io::copy(&mut input, &mut file)?;
        file.as_file()
            .set_permissions(Permissions::from_mode(mode))?;
        file.as_file().sync_all()?;
        file.persist(dest)?;
        File::open(dir)?.sync_all()?;
        Ok(())
    }

    fn command(program: &str, args: &[&str]) -> Result<Output> {
        let result = Command::new(program)
            .args(args)
            .output()
            .with_context(|| format!("run {program}"))?;
        ensure!(
            result.status.success(),
            "{program} failed: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        );
        Ok(result)
    }
}
