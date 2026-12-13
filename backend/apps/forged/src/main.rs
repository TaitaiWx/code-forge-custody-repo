mod admin;
mod ai;
mod alerts;
mod audit_delivery;
mod backup;
mod ci_schedule;
mod ci_secret_crypto;
mod cli_compat;
mod dependency_rescan;
mod git_access;
mod git_receive;
mod http;
mod infrastructure;
mod install;
mod ldap;
mod local_ci;
mod mail;
mod mail_tasks;
mod migrate_objects;
mod object_storage;
mod oidc;
mod outbound;
mod passkey;
mod post_push;
mod push_ci;
mod push_mirrors;
mod push_pull_request;
mod receive_hook;
mod replicate;
mod repository_deletion;
mod repository_index;
mod repository_stats;
mod repository_storage;
mod repository_transfer;
mod runner_scheduler;
mod saml;
mod secret_history;
mod self_test;
mod ssh;
mod storage_maintenance;
mod system_observability;
mod webhooks;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use forged::{config::Config, health};
use forged_git::Phase;
use forged_store::{Access, Database, Store};
use std::env;
use std::io;
use std::path::PathBuf;

const VERSION: &str = match option_env!("FORGED_VERSION") {
    Some(version) => version,
    None => "dev",
};

#[derive(Parser)]
#[command(version = VERSION, about = "Forge code hosting and CI")]
struct Cli {
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    #[command(short_flag = 'v')]
    Version,
    Doctor,
    /// Hold PostgreSQL Runner admission closed until stdin closes, or report busy.
    CiDrain,
    /// Start an isolated instance and verify that the application is ready.
    SelfTest,
    /// Install and enable Forge as a Linux systemd service.
    Install(install::Options),
    Init {
        #[arg(long, default_value = "admin")]
        admin: String,
        #[arg(long, default_value = "admin@localhost")]
        email: String,
        /// Read the initial admin password from redirected standard input.
        #[arg(long)]
        password_stdin: bool,
    },
    Schema {
        #[command(subcommand)]
        command: SchemaCommand,
    },
    /// Import a stopped SQLite installation into an empty PostgreSQL schema.
    MigrateDb,
    /// Copy existing LFS, CI artifacts and release assets between local storage and S3.
    MigrateObjects(migrate_objects::Options),
    Repo {
        #[command(subcommand)]
        command: RepositoryCommand,
    },
    User {
        #[command(subcommand)]
        command: UserCommand,
    },
    Audit {
        #[command(subcommand)]
        command: AuditCommand,
    },
    /// Inspect site alert ownership or hand off a drained alert queue.
    Alerts {
        #[command(subcommand)]
        command: AlertsCommand,
    },
    Backup(backup::BackupOptions),
    Restore(backup::RestoreOptions),
    Replicate(replicate::Options),
    SamlKeygen(saml::Options),
    /// Start code hosting, the web application and CI.
    Serve {
        #[arg(long)]
        http: Option<String>,
        #[arg(long, value_name = "ADDR", conflicts_with = "no_ssh")]
        ssh: Option<String>,
        /// Serve Git over HTTP without starting the SSH listener.
        #[arg(long)]
        no_ssh: bool,
        /// Apply schema migrations before serving requests.
        #[arg(long)]
        migrate: bool,
    },
    /// Run the infrastructure probes and read-only setup status endpoint.
    ServeInfrastructure {
        #[arg(long)]
        http: Option<String>,
    },
    /// Serve authorized repository reads.
    ServeRead {
        #[arg(long)]
        http: Option<String>,
    },
    /// Serve repository reads and authenticated LFS uploads.
    ServeStorage {
        #[arg(long)]
        http: Option<String>,
    },
    /// Serve repository reads, LFS and guarded Git pushes over smart HTTP.
    ServeGit {
        #[arg(long)]
        http: Option<String>,
        /// Also listen for Git SSH on this address.
        #[arg(long, value_name = "ADDR")]
        ssh: Option<String>,
    },
    /// Serve Git HTTP, LFS, repository CI controls and the external Runner protocol.
    ServeCi {
        #[arg(long)]
        http: Option<String>,
        /// Also listen for Git SSH on this address.
        #[arg(long, value_name = "ADDR")]
        ssh: Option<String>,
    },
    #[command(hide = true)]
    GitCheckReceive,
    #[command(hide = true)]
    GitRecordPush,
    #[command(hide = true)]
    GitRecordRefTransaction {
        phase: JournalPhase,
    },
}

#[derive(Subcommand)]
enum SchemaCommand {
    /// Report installed, pending and unrecognized schema versions.
    Status,
    /// Apply the current Forge SQL migrations.
    Migrate,
}

#[derive(Subcommand)]
enum RepositoryCommand {
    List,
    /// Permanently delete a repository and its Git data.
    #[command(visible_alias = "rm")]
    Delete {
        repository: String,
    },
    /// Transfer a repository to another personal account.
    Transfer {
        repository: String,
        new_owner: String,
    },
    Archive {
        repository: String,
    },
    Unarchive {
        repository: String,
    },
    /// Compare active repositories with a proposed repository-ID layout.
    Layout {
        #[arg(long)]
        id: Option<i64>,
        #[arg(long)]
        id_root: Option<PathBuf>,
        #[arg(long)]
        verify_objects: bool,
    },
    /// Verify and publish a copy into the repository-ID layout while writes are stopped.
    StageLayout {
        #[arg(long)]
        id: i64,
        #[arg(long)]
        id_root: Option<PathBuf>,
        /// Confirm that Forge, mirrors, and maintenance jobs have stopped writing this repository.
        #[arg(long)]
        offline: bool,
    },
    /// Move the active Git repository and Wiki into ID-based storage.
    ActivateLayout {
        #[arg(long)]
        id: i64,
        /// Confirm that all Forge instances and external writers are stopped.
        #[arg(long)]
        offline: bool,
    },
    /// Move an ID-based repository back to its current catalog slug.
    DeactivateLayout {
        #[arg(long)]
        id: i64,
        /// Confirm that all Forge instances and external writers are stopped.
        #[arg(long)]
        offline: bool,
    },
    /// Recover a repository transfer interrupted before cleanup.
    RecoverTransfer {
        #[arg(long)]
        id: i64,
        /// Confirm that Forge and all other writers on this data volume have stopped.
        #[arg(long)]
        offline: bool,
    },
}

#[derive(Subcommand)]
enum UserCommand {
    List,
    Add {
        username: String,
        #[arg(long)]
        email: Option<String>,
        #[arg(long, action = clap::ArgAction::Set, num_args = 0..=1, require_equals = true, default_value_t = false, default_missing_value = "true")]
        admin: bool,
    },
    Passwd {
        username: String,
    },
    Quota {
        username: String,
        size: String,
    },
    Disable {
        username: String,
    },
    Enable {
        username: String,
    },
    #[command(alias = "rm")]
    Delete {
        username: String,
    },
}

#[derive(Subcommand)]
enum AuditCommand {
    Tail {
        #[arg(short = 'n', long, alias = "n", default_value_t = 50)]
        limit: i64,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        action: Option<String>,
    },
    /// Inspect the audit delivery engine or change it during a maintenance window.
    Delivery {
        #[arg(long, value_enum)]
        engine: Option<AuditEngine>,
        /// Confirm that all Forge instances and audit workers are stopped.
        #[arg(long, requires = "engine")]
        offline: bool,
    },
}

#[derive(Subcommand)]
enum AlertsCommand {
    Status,
    /// Hand off alert queue ownership after workers stop and pending alerts drain.
    HandOffToGo,
}

#[derive(Clone, ValueEnum)]
enum AuditEngine {
    Go,
    Rust,
}

#[derive(Clone, ValueEnum)]
enum JournalPhase {
    Prepared,
    Committed,
    Aborted,
}

fn main() -> std::process::ExitCode {
    let cli = Cli::parse_from(cli_compat::args());
    let mut runtime = if matches!(
        &cli.command,
        Some(
            Command::GitCheckReceive
                | Command::GitRecordPush
                | Command::GitRecordRefTransaction { .. }
        )
    ) {
        tokio::runtime::Builder::new_current_thread()
    } else {
        tokio::runtime::Builder::new_multi_thread()
    };
    let result = runtime
        .enable_all()
        .build()
        .context("start Forge runtime")
        .and_then(|runtime| runtime.block_on(run(cli)));
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("forged: {error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    let mut config = Config::from_env();
    let data_dir_override = cli.data_dir.or_else(|| {
        env::var_os("FORGED_DATA_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    });
    if let Some(data_dir) = &data_dir_override {
        config.data_dir = data_dir.clone();
    }
    match cli.command {
        None => {
            use clap::CommandFactory;
            Cli::command().print_help()?;
        }
        Some(Command::Version) => println!("forged {VERSION}"),
        Some(Command::CiDrain) => {
            use std::io::Write;
            let store = open_store(&config, Access::ReadWrite).await?;
            if let Some(_guard) = store.try_drain_ci().await? {
                println!("idle");
                io::stdout().flush()?;
                io::copy(&mut io::stdin().lock(), &mut io::sink())?;
            } else {
                println!("busy");
            }
        }
        Some(Command::Doctor) => admin::doctor(&config).await?,
        Some(Command::SelfTest) => self_test::run().await?,
        Some(Command::Install(options)) => {
            install::run(
                options,
                data_dir_override.unwrap_or_else(|| PathBuf::from("/var/lib/forged")),
            )?;
        }
        Some(Command::Init {
            admin,
            email,
            password_stdin,
        }) => admin::init(&config, &admin, &email, password_stdin).await?,
        Some(Command::Schema { command }) => admin::schema(&config, command).await?,
        Some(Command::MigrateDb) => {
            let dsn = config.postgres_dsn()?;
            let sqlite = config.db_path();
            let result = tokio::select! {
                imported = forged_store::import_sqlite(&sqlite, &dsn) => imported?,
                _ = infrastructure::shutdown() => anyhow::bail!("database import interrupted"),
            };
            println!(
                "migrated {} rows across {} tables",
                result.rows, result.tables
            );
        }
        Some(Command::MigrateObjects(options)) => migrate_objects::run(&config, options).await?,
        Some(Command::Repo { command }) => admin::repo(&config, command).await?,
        Some(Command::User { command }) => admin::user(&config, command).await?,
        Some(Command::Audit { command }) => admin::audit(&config, command).await?,
        Some(Command::Alerts { command }) => admin::alerts(&config, command).await?,
        Some(Command::Backup(options)) => backup::backup(&config, options)?,
        Some(Command::Restore(options)) => backup::restore(&config, options)?,
        Some(Command::Replicate(options)) => replicate::run(&config, options).await?,
        Some(Command::SamlKeygen(options)) => saml::run(options)?,
        Some(Command::Serve {
            http,
            ssh,
            no_ssh,
            migrate,
        }) => {
            config.use_default_runner_for_application();
            if let Some(address) = http {
                config.http_addr = address;
            }
            if let Some(address) = ssh {
                config.ssh_addr = address;
            }
            infrastructure::serve_application(&config, !no_ssh, migrate, Default::default())
                .await?;
        }
        Some(Command::ServeInfrastructure { http }) => {
            if let Some(address) = http {
                config.http_addr = address;
            }
            infrastructure::serve(&config, infrastructure::Mode::Infrastructure, false).await?;
        }
        Some(Command::ServeRead { http }) => {
            if let Some(address) = http {
                config.http_addr = address;
            }
            infrastructure::serve(&config, infrastructure::Mode::Read, false).await?;
        }
        Some(Command::ServeStorage { http }) => {
            if let Some(address) = http {
                config.http_addr = address;
            }
            infrastructure::serve(&config, infrastructure::Mode::Storage, false).await?;
        }
        Some(Command::ServeGit { http, ssh }) => {
            if let Some(address) = http {
                config.http_addr = address;
            }
            let enable_ssh = ssh.is_some();
            if let Some(address) = ssh {
                config.ssh_addr = address;
            }
            infrastructure::serve(&config, infrastructure::Mode::Git, enable_ssh).await?;
        }
        Some(Command::ServeCi { http, ssh }) => {
            if let Some(address) = http {
                config.http_addr = address;
            }
            let enable_ssh = ssh.is_some();
            if let Some(address) = ssh {
                config.ssh_addr = address;
            }
            infrastructure::serve(&config, infrastructure::Mode::Ci, enable_ssh).await?;
        }
        Some(Command::GitCheckReceive) => receive_hook::run(&config).await?,
        Some(Command::GitRecordPush) => {
            let directory = journal_dir("FORGED_PUSH_JOURNAL")?;
            forged_git::record_received_push(
                &directory,
                journal_repo()?,
                &env::var("FORGED_PUSHER").unwrap_or_default(),
                io::stdin().lock(),
            )?;
        }
        Some(Command::GitRecordRefTransaction { phase }) => {
            let phase = match phase {
                JournalPhase::Prepared => Phase::Prepared,
                JournalPhase::Committed => Phase::Committed,
                JournalPhase::Aborted => Phase::Aborted,
            };
            let directory = journal_dir("FORGED_REF_JOURNAL")?;
            let repository = env::current_dir()?;
            let receive_id = env::var("FORGED_PUSH_RECEIVE_ID").unwrap_or_default();
            let repo_id = journal_repo()?;
            let pusher = env::var("FORGED_PUSHER").unwrap_or_default();
            let input = io::stdin().lock();
            if let Some(event_id) = env::var_os("FORGED_DIRECT_EVENT_ID") {
                let event_id = event_id
                    .to_str()
                    .context("invalid direct Git publication ID")?;
                ensure!(
                    event_id == receive_id.as_str(),
                    "direct Git publication identity mismatch"
                );
                forged_git::record_direct_ref_transaction(
                    &directory,
                    &repository,
                    phase,
                    event_id,
                    repo_id,
                    &pusher,
                    input,
                )?;
            } else {
                forged_git::record_ref_transaction(
                    &directory,
                    &repository,
                    phase,
                    &receive_id,
                    repo_id,
                    &pusher,
                    input,
                )?;
            }
        }
    }
    Ok(())
}

async fn open_store(config: &Config, access: Access) -> Result<Store> {
    let dsn = config.db_dsn()?;
    let database = if config.uses_postgres() {
        Database::Postgres(dsn)
    } else {
        Database::Sqlite(config.db_path())
    };
    Store::open(&database, access).await
}

fn journal_repo() -> Result<i64> {
    env::var("FORGED_REPO_ID")
        .context("missing FORGED_REPO_ID")?
        .parse()
        .context("invalid FORGED_REPO_ID")
}

fn journal_dir(var: &str) -> Result<PathBuf> {
    Ok(env::var_os(var)
        .with_context(|| format!("missing {var}"))?
        .into())
}
