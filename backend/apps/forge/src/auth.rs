use std::{
    fs::File,
    io::{self, BufRead, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use clap::{Args, Subcommand};
use reqwest::{
    Method, Url,
    cookie::{CookieStore, Jar},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    HostOption,
    client::{self, Api},
    config::{self, Credential},
    required,
};

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Save a personal access token or mint one from a password.
    Login(LoginOptions),
    /// Forget a host's saved credentials.
    Logout(HostOption),
    /// Show the saved username for the selected host.
    Whoami(HostOption),
    /// Manage SSH public keys on the signed-in account.
    SshKey {
        #[command(subcommand)]
        command: SshKeyCommand,
    },
}

#[derive(Subcommand)]
pub(crate) enum SshKeyCommand {
    /// List registered SSH public keys and their fingerprints.
    List(HostOption),
    /// Register an OpenSSH public key from a file.
    Add(AddSshKeyOptions),
    /// Remove a registered SSH key by ID.
    Remove(RemoveSshKeyOptions),
}

#[derive(Args)]
pub(crate) struct AddSshKeyOptions {
    #[command(flatten)]
    host: HostOption,
    #[arg(value_name = "PUBLIC_KEY_FILE")]
    path: PathBuf,
    /// Name to display for this key.
    #[arg(long)]
    title: String,
}

#[derive(Args)]
pub(crate) struct RemoveSshKeyOptions {
    #[command(flatten)]
    host: HostOption,
    #[arg(value_parser = clap::value_parser!(i64).range(1..))]
    id: i64,
}

#[derive(Args)]
pub(crate) struct LoginOptions {
    #[command(flatten)]
    host: HostOption,
    /// Username, prompted when absent.
    #[arg(long)]
    user: Option<String>,
    /// Existing personal access token, prompted when absent.
    #[arg(long)]
    token: Option<String>,
    /// Account password for minting a new forge-cli token.
    #[arg(long)]
    password: Option<String>,
    /// Allow the new token to manage this account's SSH keys.
    #[arg(long, requires = "password")]
    allow_ssh_keys: bool,
}

pub(crate) fn run(command: Command) -> Result<()> {
    match command {
        Command::Login(options) => login(options),
        Command::Logout(options) => logout(options),
        Command::Whoami(options) => whoami(options),
        Command::SshKey { command } => match command {
            SshKeyCommand::List(options) => list_ssh_keys(options),
            SshKeyCommand::Add(options) => add_ssh_key(options),
            SshKeyCommand::Remove(options) => remove_ssh_key(options),
        },
    }
}

fn login(options: LoginOptions) -> Result<()> {
    let stdin = io::stdin();
    let terminal = stdin.is_terminal();
    let mut input = stdin.lock();
    let host = match options.host.host.filter(|host| !host.is_empty()) {
        Some(host) => host,
        None => prompt(&mut input, "Host (e.g. https://forge.example.com): ")?,
    };
    let host = host.trim_end_matches('/').to_owned();
    required(&host, "host required")?;
    let base = client::parse_host(&host)?;
    let user = match options.user.filter(|user| !user.is_empty()) {
        Some(user) => user,
        None => prompt(&mut input, "Username: ")?,
    };
    required(&user, "username required")?;

    let token = if let Some(password) = options.password.filter(|password| !password.is_empty()) {
        mint_pat(
            &base,
            &user,
            &password,
            &mut input,
            terminal,
            options.allow_ssh_keys,
        )
        .context("mint PAT")?
    } else if let Some(token) = options.token.filter(|token| !token.is_empty()) {
        token
    } else {
        eprintln!(
            "Paste a PAT (web UI → Settings → Tokens), or re-run with --password to mint one."
        );
        prompt_secret(&mut input, terminal, "Token (forged_pat_…): ")?
    };
    required(&token, "token required")?;

    let credential = Credential {
        user: user.clone(),
        token,
    };
    let api = Api::new(host.clone(), credential.clone())?;
    let identity = api
        .get::<Value>(api.url(&["api", "auth", "me"]))
        .context("verify credentials")?;
    ensure!(
        identity["username"]
            .as_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(&user)),
        "the token belongs to a different account"
    );
    config::update(|config| {
        config.hosts.insert(host.clone(), credential.clone());
        config.active.clone_from(&host);
        Ok(true)
    })
    .context("save config")?;

    println!("Saved credentials for {host} as {user}");
    Ok(())
}

#[derive(Deserialize)]
struct LoginResponse {
    #[serde(default)]
    totp_required: bool,
    #[serde(default)]
    totp_token: String,
}

#[derive(Deserialize)]
struct TokenResponse {
    #[serde(default)]
    plain: String,
}

fn mint_pat(
    base: &Url,
    user: &str,
    password: &str,
    input: &mut impl BufRead,
    terminal: bool,
    allow_ssh_keys: bool,
) -> Result<String> {
    let jar = Arc::new(Jar::default());
    let http = client::client_builder(Duration::from_secs(30))
        .cookie_provider(jar.clone())
        .build()?;

    let health = client::endpoint(base, &["api", "health"]);
    let bootstrap = http
        .get(health.clone())
        .send()
        .context("bootstrap CSRF cookie")?;
    client::check_status(bootstrap, client::request_location(&Method::GET, &health))?;

    let login = client::endpoint(base, &["api", "auth", "login"]);
    let response = http
        .post(login.clone())
        .json(&json!({ "username": user, "password": password }))
        .send()
        .context("login")?;
    let response: LoginResponse =
        client::check_status(response, client::request_location(&Method::POST, &login))?
            .json()
            .context("decode login response")?;

    if response.totp_required {
        required(
            &response.totp_token,
            "login response is missing the 2FA challenge",
        )?;
        let code = prompt_secret(input, terminal, "Two-factor authentication code: ")?;
        required(&code, "two-factor authentication code required")?;
        let url = client::endpoint(base, &["api", "auth", "login", "totp"]);
        let response = http
            .post(url.clone())
            .json(&json!({ "totp_token": response.totp_token, "code": code }))
            .send()
            .context("complete two-factor authentication")?;
        client::check_status(response, client::request_location(&Method::POST, &url))?;
    }

    let url = client::endpoint(base, &["api", "user", "tokens"]);
    let cookies = jar
        .cookies(&url)
        .context("server did not send a CSRF cookie")?;
    let csrf = cookies
        .to_str()?
        .split(';')
        .find_map(|cookie| cookie.trim().strip_prefix("forged_csrf="))
        .filter(|token| !token.is_empty())
        .context("server did not send a CSRF cookie")?;
    let scopes = if allow_ssh_keys {
        "repo,account:ssh"
    } else {
        "repo"
    };
    let response = http
        .post(url.clone())
        .header("X-CSRF-Token", csrf)
        .json(&json!({ "name": "forge-cli", "scopes": scopes }))
        .send()
        .context("create token")?;
    let token: TokenResponse =
        client::check_status(response, client::request_location(&Method::POST, &url))?
            .json()
            .context("decode token response")?;
    required(
        &token.plain,
        "token response missing .plain — server build too old?",
    )?;
    Ok(token.plain)
}

fn logout(options: HostOption) -> Result<()> {
    let requested = options.host.unwrap_or_default();
    let requested = requested.trim_end_matches('/');
    let mut removed = false;
    let mut target = String::new();
    config::update(|config| {
        target = if requested.is_empty() {
            config.active.clone()
        } else {
            requested.to_owned()
        };
        required(&target, "no host specified and none active")?;
        removed = config.hosts.remove(&target).is_some();
        if removed && config.active == target {
            config.active = config.hosts.keys().next().cloned().unwrap_or_default();
        }
        Ok(removed)
    })?;
    if removed {
        println!("Removed credentials for {target}");
    } else {
        println!("No saved credentials for {target}");
    }
    Ok(())
}

fn whoami(options: HostOption) -> Result<()> {
    let (host, credential) = config::load()?.resolve(options.host.as_deref())?;
    if credential.user.is_empty() {
        bail!("no credentials for {host} — run `forge auth login --host {host}`");
    }
    println!("{} on {host}", credential.user);
    Ok(())
}

#[derive(Deserialize)]
struct SshKey {
    id: i64,
    title: String,
    fingerprint: String,
}

#[derive(Deserialize)]
struct CreatedSshKey {
    id: i64,
}

fn list_ssh_keys(options: HostOption) -> Result<()> {
    let api = Api::for_host(options.host.as_deref())?;
    let keys: Vec<SshKey> = api.get(api.url(&["api", "user", "keys"]))?;
    if keys.is_empty() {
        eprintln!("(no registered SSH keys)");
    }
    for key in keys {
        println!("#{:<5}  {:<50}  {}", key.id, key.fingerprint, key.title);
    }
    Ok(())
}

fn add_ssh_key(options: AddSshKeyOptions) -> Result<()> {
    let title = options.title.trim();
    required(title, "--title required")?;
    let public_key = read_ssh_public_key(&options.path)?;
    let api = Api::for_host(options.host.host.as_deref())?;
    let key: CreatedSshKey = api.post(
        api.url(&["api", "user", "keys"]),
        &json!({"title": title, "public_key": public_key}),
    )?;
    println!("Added SSH key #{}", key.id);
    Ok(())
}

fn remove_ssh_key(options: RemoveSshKeyOptions) -> Result<()> {
    let api = Api::for_host(options.host.host.as_deref())?;
    api.delete(api.url(&["api", "user", "keys", &options.id.to_string()]))?;
    println!("Removed SSH key #{}", options.id);
    Ok(())
}

fn read_ssh_public_key(path: &Path) -> Result<String> {
    const MAX_KEY_BYTES: u64 = 64 * 1024;
    const FORMAT_ERROR: &str = "expected a file containing one OpenSSH public key";

    let metadata = path.metadata().context("open SSH public key file")?;
    ensure!(metadata.is_file(), "expected an SSH public key file");
    let mut contents = String::new();
    File::open(path)
        .context("open SSH public key file")?
        .take(MAX_KEY_BYTES + 1)
        .read_to_string(&mut contents)
        .context("read SSH public key file")?;
    ensure!(
        contents.len() as u64 <= MAX_KEY_BYTES,
        "SSH public key file is too large"
    );

    let key = contents.trim();
    ensure!(!key.contains(['\n', '\r', '\0']), FORMAT_ERROR);
    let mut fields = key.split_ascii_whitespace();
    let algorithm = fields.next().context(FORMAT_ERROR)?;
    ensure!(
        ["ssh-", "ecdsa-", "sk-"]
            .iter()
            .any(|prefix| algorithm.starts_with(prefix)),
        FORMAT_ERROR
    );
    let encoded = fields.next().context(FORMAT_ERROR)?;
    let bytes = STANDARD
        .decode(encoded)
        .or_else(|_| STANDARD_NO_PAD.decode(encoded))
        .map_err(|_| anyhow::anyhow!(FORMAT_ERROR))?;
    let algorithm_length = (algorithm.len() as u32).to_be_bytes();
    // The SSH wire format begins with a length-prefixed key algorithm name.
    ensure!(
        bytes.starts_with(&algorithm_length)
            && bytes.get(4..4 + algorithm.len()) == Some(algorithm.as_bytes()),
        FORMAT_ERROR
    );
    Ok(key.to_owned())
}

fn prompt(input: &mut impl BufRead, label: &str) -> Result<String> {
    eprint!("{label}");
    io::stderr().flush()?;
    let mut line = String::new();
    input.read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

fn prompt_secret(input: &mut impl BufRead, terminal: bool, label: &str) -> Result<String> {
    if terminal {
        Ok(rpassword::prompt_password(label)?.trim().to_owned())
    } else {
        prompt(input, label)
    }
}
