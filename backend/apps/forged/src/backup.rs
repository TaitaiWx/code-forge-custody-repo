pub(crate) mod catalog;
pub(crate) mod mirror;
pub(crate) mod scheduler;

use crate::Config;
use anyhow::{Context, Result, ensure};
use clap::Args;
use forged_backup::{
    DataArchiveDatabase, backup_data_directory, restore_data_directory, restore_postgres_dump,
};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

/// Archive the data directory in a maintenance window with application writes stopped.
#[derive(Args)]
pub struct BackupOptions {
    output: PathBuf,
    #[arg(long, action = clap::ArgAction::Set, num_args = 0..=1, require_equals = true, default_value_t = false, default_missing_value = "true")]
    encrypt: bool,
    #[arg(long)]
    passphrase_file: Option<PathBuf>,
    #[arg(long, action = clap::ArgAction::Set, num_args = 0..=1, require_equals = true, default_value_t = false, default_missing_value = "true")]
    pg_dump: bool,
}

/// Restore a data archive or a PostgreSQL dump with Forge stopped.
#[derive(Args)]
pub struct RestoreOptions {
    input: PathBuf,
    #[arg(long)]
    passphrase_file: Option<PathBuf>,
    #[arg(long, action = clap::ArgAction::Set, num_args = 0..=1, require_equals = true, default_value_t = false, default_missing_value = "true")]
    pg_dump: bool,
    #[arg(long, short, action = clap::ArgAction::Set, num_args = 0..=1, require_equals = true, default_value_t = false, default_missing_value = "true")]
    force: bool,
}

pub fn backup(config: &Config, options: BackupOptions) -> Result<()> {
    let passphrase = if options.encrypt {
        let passphrase = passphrase(config, options.passphrase_file.as_deref())?;
        ensure!(
            !passphrase.is_empty(),
            "--encrypt requires FORGED_BACKUP_PASSPHRASE or --passphrase-file"
        );
        passphrase
    } else {
        Vec::new()
    };
    config.db_dsn()?;
    let postgres_dsn = if options.pg_dump {
        ensure!(
            config.uses_postgres(),
            "--pg-dump requires the PostgreSQL installation mode"
        );
        Some(config.postgres_dsn()?)
    } else {
        None
    };
    let database = if config.uses_postgres() {
        if postgres_dsn.is_none() {
            eprintln!(
                "PostgreSQL metadata is outside the data directory. Use --pg-dump for a paired database backup."
            );
        }
        DataArchiveDatabase::Postgres {
            dump_dsn: postgres_dsn.as_deref(),
        }
    } else {
        DataArchiveDatabase::Sqlite
    };
    let _layout = lock_repository_snapshot(&config.repos_dir())?;
    let paths = backup_data_directory(&config.data_dir, &options.output, database, &passphrase)?;
    println!("backup: {}", paths.archive.display());
    if let Some(path) = paths.postgres_dump {
        println!("PostgreSQL dump: {}", path.display());
    }
    Ok(())
}

fn lock_repository_snapshot(repositories: &Path) -> Result<Option<File>> {
    if !repositories
        .try_exists()
        .context("inspect repository storage before backup")?
    {
        return Ok(None);
    }
    forged_git::try_lock_repository_snapshot(repositories)?
        .map(Some)
        .context("a repository publication, transfer or deletion is still in progress")
}

pub fn restore(config: &Config, options: RestoreOptions) -> Result<()> {
    let passphrase = passphrase(config, options.passphrase_file.as_deref())?;
    config.db_dsn()?;
    if options.pg_dump {
        ensure!(
            !options.force,
            "--force applies only to data-directory restores"
        );
        ensure!(
            config.uses_postgres(),
            "--pg-dump requires the PostgreSQL installation mode"
        );
        restore_postgres_dump(&config.postgres_dsn()?, &options.input, &passphrase)?;
        println!("PostgreSQL restored from {}", options.input.display());
    } else {
        restore_data_directory(&options.input, &config.data_dir, &passphrase, options.force)?;
        println!("restored data to {}", config.data_dir.display());
        if config.uses_postgres() {
            eprintln!("Restore the metadata separately with forged restore --pg-dump.");
        }
    }
    Ok(())
}

pub(crate) fn load_passphrase_file(config: &mut Config) -> Result<()> {
    if let Some(path) = std::env::var_os("FORGED_BACKUP_PASSPHRASE_FILE") {
        ensure!(
            config.backup_passphrase.is_empty(),
            "configure only one backup passphrase source"
        );
        let file = fs::canonicalize(&path).context("resolve backup passphrase file")?;
        ensure!(file.is_file(), "backup passphrase must be a regular file");
        if let Ok(data) = fs::canonicalize(&config.data_dir) {
            ensure!(
                !file.starts_with(data),
                "keep the backup passphrase outside the data directory"
            );
        }
        config.backup_passphrase = String::from_utf8(passphrase(config, Some(&file))?)
            .map_err(|_| anyhow::anyhow!("backup passphrase file must contain UTF-8"))?;
    }
    Ok(())
}

fn passphrase(config: &Config, file: Option<&Path>) -> Result<Vec<u8>> {
    let Some(file) = file else {
        return Ok(config.backup_passphrase.as_bytes().to_vec());
    };
    let mut value = fs::read(file).with_context(|| format!("read {}", file.display()))?;
    if let Some(newline) = value.iter().position(|&byte| byte == b'\n') {
        value.truncate(newline);
    }
    while value.last() == Some(&b'\r') {
        value.pop();
    }
    ensure!(
        !value.is_empty(),
        "passphrase file {} is empty",
        file.display()
    );
    Ok(value)
}
