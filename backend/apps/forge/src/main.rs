mod auth;
mod ci;
mod client;
mod config;
mod deploy;
mod import_org;
mod pr;
mod repo;

use std::{process::ExitCode, str::FromStr};

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};

const VERSION: &str = match option_env!("FORGED_VERSION") {
    Some(version) => version,
    None => "dev",
};

#[derive(Parser)]
#[command(
    version = VERSION,
    about = "The forged code-platform CLI",
    after_help = "Credentials are stored in ~/.config/forge/config.json (override with FORGE_CONFIG).\nHost priority: --host, FORGE_HOST, then the active host in config."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Manage saved credentials.
    Auth {
        #[command(subcommand)]
        command: auth::Command,
    },
    /// Create, list, and clone repositories.
    Repo {
        #[command(subcommand)]
        command: repo::Command,
    },
    /// Create, inspect, review, and merge pull requests.
    Pr {
        #[command(subcommand)]
        command: pr::Command,
    },
    /// Run and manage pipelines, jobs, logs, and artifacts.
    Ci {
        #[command(subcommand)]
        command: ci::Command,
    },
    /// Import repositories from a GitHub organization or user.
    ImportOrg(import_org::Options),
    /// Apply a release with health checks and rollback.
    Deploy(deploy::Options),
    /// Print the CLI version.
    Version,
}

#[derive(Args)]
struct HostOption {
    /// Override the forged base URL.
    #[arg(long, value_name = "URL")]
    host: Option<String>,
}

#[derive(Args)]
struct RepoOption {
    #[arg(value_name = "OWNER/REPO")]
    repository: Repository,

    #[command(flatten)]
    host: HostOption,
}

#[derive(Clone)]
struct Repository {
    owner: String,
    name: String,
}

impl FromStr for Repository {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (owner, name) = value.rsplit_once('/').ok_or("expected <owner>/<repo>")?;
        if value.contains('\\')
            || value
                .split('/')
                .any(|component| matches!(component, "" | "." | ".."))
        {
            return Err("expected <owner>/<repo> with valid path components");
        }
        Ok(Self {
            owner: owner.into(),
            name: name.into(),
        })
    }
}

fn run() -> Result<()> {
    match Cli::parse().command {
        Command::Auth { command } => auth::run(command),
        Command::Repo { command } => repo::run(command),
        Command::Pr { command } => pr::run(command),
        Command::Ci { command } => ci::run(command),
        Command::ImportOrg(options) => import_org::run(options),
        Command::Deploy(options) => deploy::run(options),
        Command::Version => {
            println!("forge {VERSION}");
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("forge: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn required(value: &str, message: &str) -> Result<()> {
    if value.is_empty() {
        bail!("{message}");
    }
    Ok(())
}
