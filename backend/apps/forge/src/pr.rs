use anyhow::Result;
use clap::{Args, Subcommand};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{RepoOption, client::Api, required};

#[derive(Subcommand)]
pub(crate) enum Command {
    /// List pull requests matching a state.
    List(ListOptions),
    /// Show a pull request.
    View(NumberOptions),
    /// Open a pull request.
    Create(CreateOptions),
    /// Merge a pull request.
    Merge(MergeOptions),
}

#[derive(Args)]
pub(crate) struct ListOptions {
    #[command(flatten)]
    repo: RepoOption,
    /// Pull request state (open, closed, merged, or all).
    #[arg(long, default_value = "open")]
    state: String,
}

#[derive(Args)]
pub(crate) struct NumberOptions {
    #[command(flatten)]
    repo: RepoOption,
    number: i64,
}

#[derive(Args)]
pub(crate) struct CreateOptions {
    #[command(flatten)]
    repo: RepoOption,
    /// Pull request title.
    #[arg(long)]
    title: String,
    /// Source branch.
    #[arg(long)]
    head: String,
    /// Target branch, defaulting to the repository's default branch.
    #[arg(long)]
    base: Option<String>,
    /// Pull request description in Markdown.
    #[arg(long, default_value = "")]
    body: String,
}

#[derive(Args)]
pub(crate) struct MergeOptions {
    #[command(flatten)]
    pull: NumberOptions,
    /// Merge style (ff, squash, or rebase).
    #[arg(long, default_value = "ff")]
    style: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PullRequest {
    number: i64,
    title: String,
    description: String,
    state: String,
    author: String,
    source_branch: String,
    target_branch: String,
    merge_commit: String,
}

pub(crate) fn run(command: Command) -> Result<()> {
    match command {
        Command::List(options) => list(options),
        Command::View(options) => view(options),
        Command::Create(options) => create(options),
        Command::Merge(options) => merge(options),
    }
}

fn list(options: ListOptions) -> Result<()> {
    let api = Api::for_host(options.repo.host.host.as_deref())?;
    let mut url = api.repo_url(&options.repo.repository, &["pulls"]);
    url.query_pairs_mut().append_pair("state", &options.state);
    let pulls = api
        .get::<Option<Vec<PullRequest>>>(url)?
        .unwrap_or_default();
    if pulls.is_empty() {
        eprintln!("(no {} PRs)", options.state);
    }
    for p in pulls {
        println!(
            "#{:<4}  {:<9}  {:<12}  {} → {}   {}",
            p.number, p.state, p.author, p.source_branch, p.target_branch, p.title
        );
    }
    Ok(())
}

fn view(options: NumberOptions) -> Result<()> {
    let api = Api::for_host(options.repo.host.host.as_deref())?;
    let pull: PullRequest = api.get(api.repo_url(
        &options.repo.repository,
        &["pulls", &options.number.to_string()],
    ))?;
    println!("#{}  {}  [{}]", pull.number, pull.title, pull.state);
    println!(
        "by {}   {} → {}",
        pull.author, pull.source_branch, pull.target_branch
    );
    if !pull.merge_commit.is_empty() {
        println!("merged: {}", short_sha(&pull.merge_commit));
    }
    println!();
    if !pull.description.is_empty() {
        println!("{}", pull.description);
    }
    Ok(())
}

fn create(options: CreateOptions) -> Result<()> {
    required(&options.title, "--title required")?;
    required(&options.head, "--head required (source branch)")?;
    let api = Api::for_host(options.repo.host.host.as_deref())?;
    let mut body = json!({ "title": options.title, "body": options.body, "head": options.head });
    if let Some(base) = options.base.filter(|base| !base.is_empty()) {
        body["base"] = Value::from(base);
    }
    let pull: PullRequest = api.post(api.repo_url(&options.repo.repository, &["pulls"]), &body)?;
    println!("Created PR #{}", pull.number);
    Ok(())
}

fn merge(options: MergeOptions) -> Result<()> {
    let api = Api::for_host(options.pull.repo.host.host.as_deref())?;
    let url = api.repo_url(
        &options.pull.repo.repository,
        &["pulls", &options.pull.number.to_string(), "action"],
    );
    let pull: PullRequest = api.post(url, &json!({ "action": "merge", "style": options.style }))?;
    if pull.merge_commit.is_empty() {
        println!("State: {}", pull.state);
    } else {
        println!("Merged: {}", short_sha(&pull.merge_commit));
    }
    Ok(())
}

pub(crate) fn short_sha(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}
