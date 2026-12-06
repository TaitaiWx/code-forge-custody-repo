use crate::{
    Access, AlertsCommand, AuditCommand, AuditEngine, Config, RepositoryCommand, SchemaCommand,
    UserCommand, open_store,
};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Local, Utc};
use forged_git::{ActiveRepository, Layout, RepositoryLayout};
use forged_store::{AccountChange, BrowserPasswordHash, BrowserSetupError, Repository, Store};
use serde::Serialize;
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::time::Duration;
use zeroize::Zeroizing;

mod doctor;
mod repository;

pub use doctor::doctor;

pub async fn schema(config: &Config, command: SchemaCommand) -> Result<()> {
    match command {
        SchemaCommand::Status => {
            let store = open_store(config, Access::ReadOnly).await?;
            write_json(&store.schema_status().await?)?;
        }
        SchemaCommand::Migrate => {
            std::fs::create_dir_all(&config.data_dir)?;
            let store = open_store(config, Access::ReadWrite).await?;
            store.migrate().await?;
            write_json(&store.schema_status().await?)?;
        }
    }
    Ok(())
}

pub async fn init(
    config: &Config,
    username: &str,
    email: &str,
    password_stdin: bool,
) -> Result<()> {
    ensure!(
        !username.is_empty()
            && !email.is_empty()
            && !username.contains('\0')
            && !email.contains('\0'),
        "valid username and email are required"
    );
    let password = if password_stdin {
        read_initial_password()?
    } else {
        Zeroizing::new(prompt_password(&format!(
            "Set password for admin user {username:?}: "
        ))?)
    };
    let hash = BrowserPasswordHash::new(&password)?;
    drop(password);
    config.ensure_dirs()?;
    let store = open_store(config, Access::ReadWrite).await?;
    store.migrate().await?;
    let config = config.clone();
    let id = store
        .initialize_cli_admin(username, email, hash, async move {
            tokio::task::spawn_blocking(move || config.provision_internal_token())
                .await
                .context("join internal key provisioning")?
        })
        .await
        .map_err(|error| match error {
            BrowserSetupError::SetupComplete => anyhow::anyhow!("setup already complete"),
            BrowserSetupError::AccountTaken => {
                anyhow::anyhow!("username or email is already in use")
            }
            BrowserSetupError::Maintenance(message) => {
                anyhow::anyhow!("site is in maintenance mode: {message}")
            }
            BrowserSetupError::Unavailable(error) => error,
            _ => anyhow::anyhow!("initial administrator setup is unavailable"),
        })?;
    println!("initialized forged for {username} (user {id})");
    Ok(())
}

pub async fn user(config: &Config, command: UserCommand) -> Result<()> {
    match command {
        UserCommand::List => {
            let store = open_store(config, Access::ReadOnly).await?;
            println!("ID\tUSERNAME\tEMAIL\tADMIN\tCREATED");
            for user in store.users().await? {
                println!(
                    "{}\t{}\t{}\t{}\t{}",
                    user.id,
                    user.username,
                    user.email,
                    if user.is_admin { "yes" } else { "no" },
                    date(&user.created_at)
                );
            }
        }
        UserCommand::Add {
            username,
            email,
            admin,
        } => {
            let store = open_store(config, Access::ReadWrite).await?;
            let password = prompt_password(&format!("Set password for {username:?}: "))?;
            let email = email.unwrap_or_else(|| format!("{username}@localhost"));
            let id = store
                .create_user(&username, &email, &password, admin, false)
                .await?;
            println!("created user {username} ({id})");
        }
        UserCommand::Passwd { username } => {
            let store = open_store(config, Access::ReadWrite).await?;
            let password = prompt_password(&format!("Set password for {username:?}: "))?;
            store.set_password(&username, &password).await?;
            println!("updated password for {username}");
        }
        UserCommand::Quota { username, size } => {
            let bytes = quota_bytes(&size)?;
            let store = open_store(config, Access::ReadWrite).await?;
            let username = store.set_quota(&username, bytes).await?;
            if bytes == 0 {
                println!("user {username:?} quota: unlimited");
            } else {
                println!("user {username:?} quota: {bytes} bytes ({size})");
            }
        }
        UserCommand::Disable { username } => {
            change_account(config, &username, AccountChange::Disable).await?
        }
        UserCommand::Enable { username } => {
            change_account(config, &username, AccountChange::Enable).await?
        }
        UserCommand::Delete { username } => {
            change_account(config, &username, AccountChange::Retire).await?
        }
    }
    Ok(())
}

async fn change_account(config: &Config, username: &str, change: AccountChange) -> Result<()> {
    let store = open_store(config, Access::ReadWrite).await?;
    let id = store.account_id(username).await?;
    let _mirror_lock = if matches!(change, AccountChange::Enable) {
        None
    } else {
        Some(forged_git::lock_personal_mirrors(
            &config.repos_dir(),
            id,
            Duration::from_secs(5),
        )?)
    };
    store.change_account_from_cli(id, change).await?;
    let result = match change {
        AccountChange::Disable => "disabled",
        AccountChange::Enable => "enabled",
        AccountChange::Retire => "closed",
    };
    println!("account {username:?} {result}");
    Ok(())
}

pub async fn repo(config: &Config, command: RepositoryCommand) -> Result<()> {
    let access = match &command {
        RepositoryCommand::Archive { .. }
        | RepositoryCommand::Unarchive { .. }
        | RepositoryCommand::Delete { .. }
        | RepositoryCommand::Transfer { .. } => Access::ReadWrite,
        _ => Access::ReadOnly,
    };
    let store = open_store(config, access).await?;
    match command {
        RepositoryCommand::Archive { repository } => {
            repository::archive(config, &store, &repository, true).await?
        }
        RepositoryCommand::Unarchive { repository } => {
            repository::archive(config, &store, &repository, false).await?
        }
        RepositoryCommand::Delete { repository } => {
            repository::delete(config, &store, &repository).await?
        }
        RepositoryCommand::Transfer {
            repository,
            new_owner,
        } => repository::transfer(config, &store, &repository, &new_owner).await?,
        RepositoryCommand::List => {
            println!("ID\tFULL NAME\tVISIBILITY\tDEFAULT BRANCH\tUPDATED");
            for repo in store.repositories().await? {
                println!(
                    "{}\t{}/{}\t{}\t{}\t{}",
                    repo.id,
                    repo.namespace,
                    repo.name,
                    if repo.is_private { "private" } else { "public" },
                    repo.default_branch,
                    date(&repo.updated_at)
                );
            }
        }
        RepositoryCommand::Layout {
            id,
            id_root,
            verify_objects,
        } => {
            let root = id_root.unwrap_or_else(|| config.data_dir.join("repositories"));
            let repos = config.repos_dir();
            let layout = Layout::new(repos.clone(), root);
            if let Some(id) = id {
                let repository = store.repository(id).await?;
                write_layout(&repos, &layout, &repository, verify_objects)?;
            } else {
                let mut cursor = 0;
                loop {
                    let page = store.repositories_after(cursor, 128).await?;
                    if page.is_empty() {
                        break;
                    }
                    for repository in page {
                        write_layout(&repos, &layout, &repository, verify_objects)?;
                        cursor = repository.id;
                    }
                }
            }
        }
        RepositoryCommand::StageLayout {
            id,
            id_root,
            offline,
        } => {
            ensure!(
                offline,
                "stop all writes to the repository before using --offline"
            );
            let _location = forged_git::lock_repository_location(
                &config.repos_dir(),
                id,
                Duration::from_secs(5),
            )?;
            let repository = store.repository(id).await?;
            let active = forged_git::selected_repository(
                &config.repos_dir(),
                id,
                &repository.namespace,
                &repository.name,
            )?;
            ensure!(
                active.layout == RepositoryLayout::Slug,
                "repository already uses active ID storage"
            );
            let root = id_root.unwrap_or_else(|| config.data_dir.join("repositories"));
            let layout = Layout::new(config.repos_dir(), root);
            let report = layout.stage(repository.id, &repository.namespace, &repository.name)?;
            write_json(&LayoutRow {
                repository: &repository,
                active,
                active_id_snapshot: None,
                report,
            })?;
        }
        RepositoryCommand::ActivateLayout { id, offline } => {
            switch_layout(config, &store, id, offline, RepositoryLayout::Id).await?;
        }
        RepositoryCommand::DeactivateLayout { id, offline } => {
            switch_layout(config, &store, id, offline, RepositoryLayout::Slug).await?;
        }
        RepositoryCommand::RecoverTransfer { id, offline } => {
            ensure!(
                offline,
                "stop all repository writers before recovering a transfer"
            );
            let repos = config.repos_dir();
            let _queue =
                forged_git::lock_repository_merge_queue(&repos, id, Duration::from_secs(5)).await?;
            let _location =
                forged_git::lock_repository_location(&repos, id, Duration::from_secs(5))?;
            let (namespace, name) = store.repository_transfer_location(id).await?;
            let recovered = forged_git::recover_repository_transfer(&repos, id, &namespace, &name)?;
            write_json(
                &serde_json::json!({"repository_id": id, "namespace": namespace, "name": name, "recovered": recovered}),
            )?;
        }
    }
    Ok(())
}

fn quota_bytes(value: &str) -> Result<i64> {
    let value = value.trim().to_ascii_uppercase();
    let number_end = value
        .trim_end_matches(|c: char| c.is_ascii_alphabetic())
        .len();
    let (number, suffix) = value.split_at(number_end);
    let shift = match suffix {
        "" => 0,
        "K" | "KB" => 10,
        "M" | "MB" => 20,
        "G" | "GB" => 30,
        "T" | "TB" => 40,
        _ => bail!("unknown quota size unit {suffix:?}"),
    };
    number
        .trim()
        .parse::<i64>()
        .context("invalid quota size")?
        .checked_mul(1 << shift)
        .context("quota size exceeds the supported range")
}

async fn switch_layout(
    config: &Config,
    store: &Store,
    id: i64,
    offline: bool,
    target: RepositoryLayout,
) -> Result<()> {
    ensure!(
        offline,
        "stop all Forge instances and external writers before using --offline"
    );
    let repos = config.repos_dir();
    let _queue =
        forged_git::lock_repository_merge_queue(&repos, id, Duration::from_secs(5)).await?;
    let _location = forged_git::lock_repository_location(&repos, id, Duration::from_secs(5))?;
    let (namespace, name) = store.repository_transfer_location(id).await?;
    ensure!(
        !name.to_ascii_lowercase().ends_with(".wiki")
            && !store.wiki_path_claimed(&namespace, &name).await?,
        "legacy repository slug and Wiki path require manual review"
    );
    let active = forged_git::change_repository_layout(&repos, id, &namespace, &name, target)?;
    write_json(&serde_json::json!({ "repository_id": id, "active": active }))
}

fn write_layout(
    repos: &std::path::Path,
    layout: &Layout,
    repository: &Repository,
    verify_objects: bool,
) -> Result<()> {
    let _location =
        forged_git::lock_repository_location(repos, repository.id, Duration::from_secs(5))?;
    let repos = repos.canonicalize()?;
    let active = forged_git::selected_repository(
        &repos,
        repository.id,
        &repository.namespace,
        &repository.name,
    )?;
    let active_id_snapshot = (active.layout == RepositoryLayout::Id)
        .then(|| active.snapshot(&repos, repository.id, verify_objects))
        .transpose()?;
    let report = layout
        .compare(
            repository.id,
            &repository.namespace,
            &repository.name,
            verify_objects,
        )
        .with_context(|| {
            format!(
                "repository {} ({}/{})",
                repository.id, repository.namespace, repository.name
            )
        })?;
    write_json(&LayoutRow {
        repository,
        active,
        active_id_snapshot,
        report,
    })
}

#[derive(Serialize)]
struct LayoutRow<'a> {
    repository: &'a Repository,
    active: ActiveRepository,
    #[serde(skip_serializing_if = "Option::is_none")]
    active_id_snapshot: Option<forged_git::RepoSnapshot>,
    report: forged_git::LayoutReport,
}

pub async fn alerts(config: &Config, command: AlertsCommand) -> Result<()> {
    let store = match command {
        AlertsCommand::Status => open_store(config, Access::ReadOnly).await?,
        AlertsCommand::HandOffToGo => {
            let store = open_store(config, Access::ReadWrite).await?;
            ensure!(
                store.hand_off_alerts_to_go().await?,
                "an alert evaluator is active or deliveries are still queued"
            );
            store
        }
    };
    write_json(&serde_json::json!({"engine": store.alert_evaluation_engine().await?}))
}

pub async fn audit(config: &Config, command: AuditCommand) -> Result<()> {
    let (limit, action, since) = match command {
        AuditCommand::Tail {
            limit,
            action,
            since,
        } => (limit, action, since),
        AuditCommand::Delivery { engine, offline } => {
            let store = if let Some(engine) = engine {
                ensure!(
                    offline,
                    "stop all Forge instances and audit workers before changing delivery engine"
                );
                let store = open_store(config, Access::ReadWrite).await?;
                store
                    .set_audit_delivery_engine(match engine {
                        AuditEngine::Go => "go",
                        AuditEngine::Rust => "rust",
                    })
                    .await?;
                store
            } else {
                open_store(config, Access::ReadOnly).await?
            };
            return write_json(
                &serde_json::json!({"engine": store.audit_delivery_engine().await?}),
            );
        }
    };
    let since = since
        .as_deref()
        .map(DateTime::parse_from_rfc3339)
        .transpose()
        .context("--since must be RFC3339")?
        .map(|time| time.with_timezone(&Utc));
    let store = open_store(config, Access::ReadOnly).await?;
    let events = store
        .audit_events(
            action.as_deref().filter(|value| !value.is_empty()),
            since,
            limit,
        )
        .await?;
    println!("TIME\tACTOR\tACTION\tTARGET\tIP\tDETAIL");
    for event in events.into_iter().rev() {
        let ts = DateTime::parse_from_rfc3339(&event.ts)
            .map(|value| {
                value
                    .with_timezone(&Local)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or(event.ts);
        let actor = if event.actor_name.is_empty() {
            "(system)"
        } else {
            &event.actor_name
        };
        let mut detail: String = event.detail.chars().take(60).collect();
        if detail.len() < event.detail.len() {
            detail.push('…');
        }
        println!(
            "{ts}\t{actor}\t{}\t{}/{}\t{}\t{}",
            event.action, event.target_type, event.target_id, event.ip, detail
        );
    }
    Ok(())
}

fn prompt_password(prompt: &str) -> Result<String> {
    let stdin = io::stdin();
    let line = if stdin.is_terminal() {
        rpassword::prompt_password(prompt)?
    } else {
        let mut line = String::new();
        stdin.lock().read_line(&mut line)?;
        line
    };
    let password = line.trim();
    ensure!(
        password.len() >= 8,
        "password must be at least 8 characters"
    );
    Ok(password.to_owned())
}

fn read_initial_password() -> Result<Zeroizing<String>> {
    const MAX_INPUT_BYTES: u64 = 16 * 1024;
    let input = io::stdin();
    ensure!(
        !input.is_terminal(),
        "--password-stdin requires redirected standard input"
    );
    let mut password = Zeroizing::new(String::new());
    input
        .lock()
        .take(MAX_INPUT_BYTES + 1)
        .read_line(&mut password)?;
    ensure!(
        password.len() as u64 <= MAX_INPUT_BYTES,
        "password input exceeds 16 KiB"
    );
    if password.ends_with('\n') {
        password.pop();
        if password.ends_with('\r') {
            password.pop();
        }
    }
    ensure!(
        password.len() >= 8,
        "password must be at least 8 characters"
    );
    Ok(password)
}

fn date(value: &str) -> &str {
    value.get(..10).unwrap_or(value)
}

fn write_json<T: Serialize>(value: &T) -> Result<()> {
    let mut out = io::stdout().lock();
    value.serialize(&mut serde_json::Serializer::new(&mut out))?;
    out.write_all(b"\n")?;
    Ok(())
}
