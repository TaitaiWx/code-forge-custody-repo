use std::{fs, io};

use anyhow::{Context, Result, ensure};
use forged::health::{executable_in_path, probe_directory};
use forged_store::{Access, DatabaseStatus};
use tokio::net::TcpListener;

use crate::{Config, open_store};

use super::write_json;

pub async fn doctor(config: &Config) -> Result<()> {
    config.validate()?;
    println!("data_dir: {}", config.data_dir.display());
    println!(
        "http_addr: {}    ssh_addr: {}",
        config.http_addr, config.ssh_addr
    );
    let mut errors = Vec::new();

    for (name, path, required) in [
        ("data", config.data_dir.clone(), true),
        ("repositories", config.repos_dir(), true),
        ("CI cache", config.ci_work_dir(), false),
        ("artifacts", config.artifacts_dir(), false),
        ("release assets", config.release_assets_dir(), false),
        ("backups", config.backups_dir(), false),
        ("package registry", config.data_dir.join("registry"), false),
    ] {
        match probe_directory(&path, ".forged-doctor-") {
            Ok(()) => println!("{name} directory writable: {}", path.display()),
            Err(error) if !required && error.kind() == io::ErrorKind::NotFound => {
                eprintln!(
                    "warning: {name} directory has not been created: {}",
                    path.display()
                );
            }
            Err(error) => errors.push(format!(
                "{name} directory unavailable: {}: {error}",
                path.display()
            )),
        }
    }

    if let Err(error) = check_database(config).await {
        errors.push(format!("database check failed: {error:#}"));
    }
    if let Err(error) = forged_git::check_receive_git() {
        errors.push(format!("Git dependency check failed: {error:#}"));
    } else {
        println!("Git reference transactions available");
    }
    for (required, binary) in [
        (
            config.ci_local_runner_dir.is_some() && config.ci_docker,
            "docker",
        ),
        (
            config.uses_postgres() && config.backup_postgres_dump,
            "pg_dump",
        ),
        (
            config.uses_postgres() && config.backup_postgres_dump,
            "pg_restore",
        ),
    ] {
        if required {
            if executable_in_path(binary) {
                println!("{binary} executable available");
            } else {
                errors.push(format!("{binary} executable missing from PATH"));
            }
        }
    }

    for (name, path) in [
        ("internal key", config.internal_token_path()),
        ("SSH host key", config.host_key_path()),
    ] {
        match fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() => println!("{name} present"),
            Ok(_) => errors.push(format!("{name} is not a file: {}", path.display())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                eprintln!("warning: {name} missing: {}", path.display());
            }
            Err(error) => errors.push(format!("could not inspect {name}: {error}")),
        }
    }
    for (name, address) in [
        ("HTTP", config.http_bind_addr()?),
        ("SSH", config.ssh_bind_addr()?),
    ] {
        match TcpListener::bind(&address).await {
            Ok(_) => println!("{name} port available: {address}"),
            Err(error) => eprintln!("warning: {name} port probe {address}: {error}"),
        }
    }
    println!("SMTP configured: {}", !config.smtp_host.is_empty());
    println!("AI provider configured: {}", !config.ai_api_key.is_empty());

    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
}

async fn check_database(config: &Config) -> Result<()> {
    let store = open_store(config, Access::ReadOnly).await?;
    ensure!(
        store.probe().await? == DatabaseStatus::Available,
        "PostgreSQL is read-only"
    );
    let status = store.schema_status().await.context("read schema history")?;
    write_json(&status)?;
    ensure!(
        status.unknown.is_empty(),
        "unrecognized schema migrations are installed"
    );
    ensure!(status.pending.is_empty(), "pending schema migrations");
    Ok(())
}
