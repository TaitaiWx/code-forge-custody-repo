use std::{
    collections::BTreeMap,
    env,
    io::{BufRead, BufReader},
    path::PathBuf,
    process,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use clap::{ArgAction, Args, Subcommand};
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    HostOption, RepoOption,
    client::{self, Api},
    config::{self, Credential},
};

mod history;

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Create a repository.
    Create(CreateOptions),
    /// List a user's or organization's repositories.
    List(ListOptions),
    /// Clone a repository over HTTP(S) or SSH.
    Clone(CloneOptions),
    /// Import GitHub discussions, releases and verified assets into an existing Forge repository.
    ImportHistory(history::Options),
    /// Compare the default branch, branches and tags of two Git remotes without writing.
    VerifyMigration { source: String, target: String },
}

#[derive(Args)]
pub(crate) struct CreateOptions {
    name: String,
    /// Create a private repository, which is the default.
    #[arg(long, action = ArgAction::Set, num_args = 0..=1, require_equals = true, default_value_t = true, default_missing_value = "true")]
    private: bool,
    /// Create a public repository.
    #[arg(long, action = ArgAction::Set, num_args = 0..=1, require_equals = true, default_value_t = false, default_missing_value = "true")]
    public: bool,
    /// Repository description.
    #[arg(long, default_value = "")]
    description: String,
    /// Organization namespace, defaulting to the signed-in user.
    #[arg(long)]
    owner: Option<String>,
    #[command(flatten)]
    host: HostOption,
}

#[derive(Args)]
pub(crate) struct ListOptions {
    /// User or organization, defaulting to the saved username.
    #[arg(long)]
    owner: Option<String>,
    #[command(flatten)]
    host: HostOption,
}

#[derive(Args)]
pub(crate) struct CloneOptions {
    #[command(flatten)]
    repo: RepoOption,
    /// Clone with Git's SSH configuration and keys.
    #[arg(long)]
    ssh: bool,
    #[arg(long, help = "Check out a specific branch or tag")]
    branch: Option<String>,
    #[arg(long, help = "Fetch only the selected branch")]
    single_branch: bool,
    #[arg(
        long,
        help = "Limit history to N commits on one branch",
        value_name = "N"
    )]
    depth: Option<std::num::NonZeroU32>,
    #[arg(long, help = "Start with only top-level files in the working tree")]
    sparse: bool,
    #[arg(long, help = "Leave Git LFS pointers in place during clone")]
    skip_lfs: bool,
    /// Destination directory, defaulting to the repository name.
    #[arg(long)]
    dir: Option<PathBuf>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Repo {
    owner: String,
    name: String,
    description: String,
    is_private: bool,
}

#[derive(Deserialize)]
struct Repositories {
    repos: Option<Vec<Repo>>,
}

#[derive(Deserialize)]
struct CloneUrls {
    ssh_url: String,
}

pub(crate) fn run(command: Command) -> Result<()> {
    match command {
        Command::Create(options) => create(options),
        Command::List(options) => list(options),
        Command::Clone(options) => clone_repo(options),
        Command::ImportHistory(options) => history::run(options),
        Command::VerifyMigration { source, target } => verify_migration(&source, &target),
    }
}

fn create(options: CreateOptions) -> Result<()> {
    let api = Api::for_host(options.host.host.as_deref())?;
    let owner = options.owner.as_deref().filter(|owner| !owner.is_empty());
    let mut body = json!({
        "name": options.name,
        "description": options.description,
        "is_private": options.private && !options.public,
    });
    if let Some(owner) = owner {
        body["owner"] = Value::from(owner);
    }
    let created: Repo = api.post(api.url(&["api", "repos"]), &body)?;
    let name = if created.name.is_empty() {
        options.name.trim()
    } else {
        &created.name
    };
    let owner = if created.owner.is_empty() {
        owner.unwrap_or(&api.credential.user)
    } else {
        &created.owner
    };
    let slug = format!("{owner}/{name}");
    println!("Created {}/{slug}", api.host);
    println!("Clone:  forge repo clone {slug}");
    Ok(())
}

fn list(options: ListOptions) -> Result<()> {
    let api = Api::for_host(options.host.host.as_deref())?;
    let owner = options
        .owner
        .as_deref()
        .filter(|owner| !owner.is_empty())
        .unwrap_or(&api.credential.user);
    ensure!(
        !owner.is_empty(),
        "no owner specified and no active user — run `forge auth login`"
    );

    let repos = match api.get::<Option<Vec<Repo>>>(api.url(&["api", "users", owner, "repos"])) {
        Ok(repos) => repos,
        Err(error) if client::not_found(&error) => {
            let profile: Repositories = match api.get(api.url(&["api", "users", owner])) {
                Err(error) if client::not_found(&error) => {
                    api.get(api.url(&["api", "orgs", owner]))?
                }
                result => result?,
            };
            profile.repos
        }
        Err(error) => return Err(error),
    }
    .unwrap_or_default();

    if repos.is_empty() {
        eprintln!("(no repos)");
    }
    for repo in repos {
        let visibility = if repo.is_private { "private" } else { "public" };
        let slug = format!("{}/{}", repo.owner, repo.name);
        println!("{slug:<40}  {visibility:<7}  {}", repo.description);
    }
    Ok(())
}

fn clone_repo(options: CloneOptions) -> Result<()> {
    let (host, credential) = config::load()?.resolve(options.repo.host.host.as_deref())?;
    let repo = options.repo.repository;
    let (url, http_credential) = if options.ssh {
        let api = Api::new(host, credential)?;
        let urls: CloneUrls = api.get(api.repo_url(&repo, &["clone-urls"]))?;
        ensure!(
            !urls.ssh_url.is_empty(),
            "server did not advertise an SSH clone URL"
        );
        let url = Url::parse(&urls.ssh_url).context("invalid SSH clone URL from server")?;
        ensure!(
            url.scheme() == "ssh"
                && url.has_host()
                && url.username() == "git"
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "invalid SSH clone URL from server"
        );
        (url, None)
    } else {
        let base = client::parse_host(&host)?;
        let url = client::endpoint(&base, &[&repo.owner, &format!("{}.git", repo.name)]);
        (url, Some(credential))
    };
    let mut command = process::Command::new("git");
    command.args(["-c", "fetch.unpackLimit=1", "clone"]);
    if let Some(branch) = options.branch {
        command.arg("--branch").arg(branch);
    }
    if options.single_branch {
        command.arg("--single-branch");
    }
    if let Some(depth) = options.depth {
        command.arg("--depth").arg(depth.to_string());
    }
    if options.sparse {
        command.arg("--sparse");
    }
    if options.skip_lfs {
        command.env("GIT_LFS_SKIP_SMUDGE", "1");
    }
    command.args(["--", url.as_str()]);
    if let Some(dir) = options.dir.filter(|dir| !dir.as_os_str().is_empty()) {
        command.arg(dir);
    }
    if let Some(credential) = http_credential
        && !credential.user.is_empty()
        && !credential.token.is_empty()
    {
        configure_clone_auth(&mut command, url.as_str(), &credential)?;
    }
    let status = command.status().context("git clone failed")?;
    ensure!(status.success(), "git clone failed: {status}");
    Ok(())
}

fn configure_clone_auth(
    command: &mut process::Command,
    url: &str,
    credential: &Credential,
) -> Result<()> {
    // Apply auth to this process and repository URL only. A normal clone records the clean URL.
    let mut index = env::var("GIT_CONFIG_COUNT")
        .ok()
        .filter(|value| !value.is_empty())
        .map_or(Ok(0_usize), |value| value.parse())
        .context("invalid GIT_CONFIG_COUNT")?;
    let encoded = STANDARD.encode(format!("{}:{}", credential.user, credential.token));
    let config = [
        (
            format!("http.{url}.extraHeader"),
            format!("Authorization: Basic {encoded}"),
        ),
        (format!("http.{url}.followRedirects"), "false".into()),
    ];
    for (key, value) in config {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
        index = index.checked_add(1).context("invalid GIT_CONFIG_COUNT")?;
    }
    command
        .env("GIT_CONFIG_COUNT", index.to_string())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_TRACE_REDACT", "1")
        .env("GIT_TRACE2", "0")
        .env("GIT_TRACE2_EVENT", "0")
        .env("GIT_TRACE2_PERF", "0");
    Ok(())
}

fn remote_refs(remote: &str) -> Result<BTreeMap<String, String>> {
    let mut git = process::Command::new("git")
        .args([
            "ls-remote",
            "--symref",
            "--",
            remote,
            "HEAD",
            "refs/heads/*",
            "refs/tags/*",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "https:ssh:http:file")
        .stdout(process::Stdio::piped())
        .spawn()
        .context("start git ls-remote")?;
    let mut refs = BTreeMap::new();
    let result = (|| -> Result<()> {
        for row in BufReader::new(git.stdout.take().unwrap()).lines() {
            let row = row?;
            let (value, name) = row
                .split_once('\t')
                .context("invalid Git ref advertisement")?;
            if name == "HEAD" && !value.starts_with("ref: ") || name.ends_with("^{}") {
                continue;
            }
            refs.insert(name.to_owned(), value.to_owned());
        }
        Ok(())
    })();
    let status = git.wait()?;
    result?;
    ensure!(status.success(), "git ls-remote failed: {status}");
    Ok(refs)
}

fn verify_migration(source: &str, target: &str) -> Result<()> {
    let expected = remote_refs(source)?;
    ensure!(
        !expected.is_empty(),
        "source advertised no refs, cannot verify migration"
    );
    let mut actual = remote_refs(target)?;
    let mut errors = 0;
    for (name, value) in &expected {
        match actual.remove(name) {
            Some(found) if found == *value => continue,
            Some(found) => eprintln!("changed {name}  source={value}  target={found}"),
            None => eprintln!("missing {name}  source={value}"),
        }
        errors += 1;
    }
    for name in actual.keys() {
        eprintln!("target-only {name}");
    }
    println!(
        "{} source refs matched, {errors} missing or changed, {} target-only",
        expected.len() - errors,
        actual.len()
    );
    ensure!(errors == 0, "source refs are not fully preserved");
    Ok(())
}
