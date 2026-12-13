use anyhow::{Context, Result, ensure};
use clap::{ArgGroup, Args, Subcommand};
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    RepoOption,
    client::{self, Api},
    required,
};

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
    /// Submit an approval, change request, or review comment.
    Review(ReviewOptions),
    /// List submitted reviews.
    Reviews(NumberOptions),
    /// List requested reviewers and their decisions.
    Reviewers(NumberOptions),
    /// Request a review from a user.
    RequestReview(ReviewerOptions),
    /// Remove a requested reviewer.
    RemoveReviewer(ReviewerOptions),
    /// Show recent CI runs for the pull request's current head.
    Checks(NumberOptions),
    /// Inspect and manage pull requests in the merge queue.
    Queue {
        #[command(subcommand)]
        command: QueueCommand,
    },
}

#[derive(Subcommand)]
pub(crate) enum QueueCommand {
    /// List queue entries for a branch or show configured queues.
    List(QueueListOptions),
    /// Add a pull request to the merge queue.
    Add(NumberOptions),
    /// Remove a pull request from the merge queue.
    Remove(NumberOptions),
}

#[derive(Args)]
pub(crate) struct QueueListOptions {
    #[command(flatten)]
    repo: RepoOption,
    /// Target branch. Omit to list merge queue settings.
    #[arg(long)]
    branch: Option<String>,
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

#[derive(Args)]
#[command(group(ArgGroup::new("verdict").required(true).args(["approve", "request_changes", "comment"])))]
pub(crate) struct ReviewOptions {
    #[command(flatten)]
    pull: NumberOptions,
    /// Approve the pull request.
    #[arg(long)]
    approve: bool,
    /// Submit a review requesting changes.
    #[arg(long)]
    request_changes: bool,
    /// Submit a review without a verdict. Requires --body.
    #[arg(long)]
    comment: bool,
    /// Review text in Markdown.
    #[arg(long)]
    body: Option<String>,
    /// Full SHA of the reviewed commit. Decisions default to the current head.
    #[arg(long, value_name = "SHA", value_parser = full_sha)]
    head_sha: Option<String>,
}

#[derive(Args)]
pub(crate) struct ReviewerOptions {
    #[command(flatten)]
    pull: NumberOptions,
    username: String,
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

#[derive(Deserialize)]
struct PullRequestHead {
    head_sha: String,
}

#[derive(Deserialize)]
struct Review {
    id: i64,
    author: String,
    verdict: String,
    body: String,
    head_sha: String,
}

#[derive(Deserialize)]
struct ReviewSubmission {
    review: Review,
}

#[derive(Deserialize)]
struct Reviewer {
    user_id: i64,
    username: String,
    state: String,
    #[serde(default)]
    stale: bool,
}

#[derive(Deserialize)]
struct CheckRuns {
    items: Vec<CheckRun>,
}

#[derive(Deserialize)]
struct CheckRun {
    id: i64,
    workflow: String,
    status: String,
    jobs_finished: i64,
    jobs_total: i64,
}

#[derive(Deserialize)]
struct QueueSetting {
    branch: String,
    workflow: String,
    dependency_scan_job: Option<String>,
    sast_scan_job: Option<String>,
}

#[derive(Deserialize)]
struct QueueEntry {
    id: i64,
    pr_number: i64,
    target_branch: String,
    status: String,
    pipeline_id: Option<i64>,
    candidate_sha: Option<String>,
    reason: Option<String>,
}

impl NumberOptions {
    fn api(&self) -> Result<Api> {
        Api::for_host(self.repo.host.host.as_deref())
    }

    fn url(&self, api: &Api, collection: &str, suffix: &[&str]) -> Url {
        let number = self.number.to_string();
        let mut segments = vec![collection, number.as_str()];
        segments.extend_from_slice(suffix);
        api.repo_url(&self.repo.repository, &segments)
    }

    fn head_sha(&self, api: &Api) -> Result<String> {
        let head: PullRequestHead = match api.get(self.url(api, "prs", &["head"])) {
            Err(error) if client::not_found(&error) => {
                api.get(self.url(api, "pulls", &["diff"]))?
            }
            result => result?,
        };
        full_sha(&head.head_sha)
            .map_err(|message| anyhow::anyhow!("PR #{}: {message}", self.number))
    }

    fn reviewers(&self, api: &Api) -> Result<Vec<Reviewer>> {
        api.get(self.url(api, "prs", &["reviewers"]))
    }
}

pub(crate) fn run(command: Command) -> Result<()> {
    match command {
        Command::List(options) => list(options),
        Command::View(options) => view(options),
        Command::Create(options) => create(options),
        Command::Merge(options) => merge(options),
        Command::Review(options) => review(options),
        Command::Reviews(options) => reviews(options),
        Command::Reviewers(options) => reviewers(options),
        Command::RequestReview(options) => request_review(options),
        Command::RemoveReviewer(options) => remove_reviewer(options),
        Command::Checks(options) => checks(options),
        Command::Queue { command } => match command {
            QueueCommand::List(options) => queue_list(options),
            QueueCommand::Add(options) => queue_add(options),
            QueueCommand::Remove(options) => queue_remove(options),
        },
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
    let api = options.api()?;
    let pull: PullRequest = api.get(options.url(&api, "pulls", &[]))?;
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
    let api = options.pull.api()?;
    let url = options.pull.url(&api, "pulls", &["action"]);
    let pull: PullRequest = api.post(url, &json!({ "action": "merge", "style": options.style }))?;
    if pull.merge_commit.is_empty() {
        println!("State: {}", pull.state);
    } else {
        println!("Merged: {}", short_sha(&pull.merge_commit));
    }
    Ok(())
}

fn review(options: ReviewOptions) -> Result<()> {
    let body = options.body.as_deref().unwrap_or_default();
    ensure!(
        !options.comment || !body.trim().is_empty(),
        "--comment requires a non-empty --body"
    );
    let verdict = if options.approve {
        "approve"
    } else if options.request_changes {
        "request_changes"
    } else {
        "comment"
    };
    let api = options.pull.api()?;
    let head_sha = match options.head_sha {
        None if !options.comment => Some(options.pull.head_sha(&api)?),
        head_sha => head_sha,
    };
    let submission: ReviewSubmission = api.post(
        options.pull.url(&api, "pulls", &["reviews", "submit"]),
        &json!({"verdict": verdict, "body": body, "head_sha": head_sha}),
    )?;
    println!(
        "Submitted review #{} on PR #{} ({})",
        submission.review.id, options.pull.number, submission.review.verdict
    );
    Ok(())
}

fn reviews(options: NumberOptions) -> Result<()> {
    let api = options.api()?;
    let reviews: Vec<Review> = api.get(options.url(&api, "pulls", &["reviews", "list"]))?;
    if reviews.is_empty() {
        eprintln!("(no submitted reviews)");
    }
    for review in reviews {
        println!(
            "#{:<5}  {:<15}  {:<20}  {}",
            review.id,
            review.verdict,
            review.author,
            short_sha(&review.head_sha)
        );
        if !review.body.is_empty() {
            println!("{}", review.body);
        }
    }
    Ok(())
}

fn reviewers(options: NumberOptions) -> Result<()> {
    let api = options.api()?;
    let reviewers = options.reviewers(&api)?;
    if reviewers.is_empty() {
        eprintln!("(no requested reviewers)");
    }
    for reviewer in reviewers {
        let stale = if reviewer.stale { " (stale)" } else { "" };
        println!("{:<20}  {}{stale}", reviewer.username, reviewer.state);
    }
    Ok(())
}

fn request_review(options: ReviewerOptions) -> Result<()> {
    let username = options.username.trim();
    required(username, "reviewer username required")?;
    let api = options.pull.api()?;
    api.post_empty(
        options.pull.url(&api, "prs", &["reviewers"]),
        &json!({"username": username}),
    )?;
    println!(
        "Requested a review from {username} on PR #{}",
        options.pull.number
    );
    Ok(())
}

fn remove_reviewer(options: ReviewerOptions) -> Result<()> {
    let username = options.username.trim();
    required(username, "reviewer username required")?;
    let api = options.pull.api()?;
    let reviewer = options
        .pull
        .reviewers(&api)?
        .into_iter()
        .find(|reviewer| reviewer.username.eq_ignore_ascii_case(username))
        .with_context(|| {
            format!(
                "{username} is not a requested reviewer on PR #{}",
                options.pull.number
            )
        })?;
    api.delete(
        options
            .pull
            .url(&api, "prs", &["reviewers", &reviewer.user_id.to_string()]),
    )?;
    println!(
        "Removed {} from PR #{} reviewers",
        reviewer.username, options.pull.number
    );
    Ok(())
}

fn checks(options: NumberOptions) -> Result<()> {
    let api = options.api()?;
    let head_sha = options.head_sha(&api)?;
    let repo = &options.repo.repository;
    let mut url = api.url(&["api", "pipelines"]);
    url.query_pairs_mut()
        .append_pair("owner", &repo.owner)
        .append_pair("repository", &repo.name)
        .append_pair("commit", &head_sha)
        .append_pair("limit", "10");
    let runs: CheckRuns = api.get(url)?;
    println!("PR #{} checks at {}", options.number, short_sha(&head_sha));
    if runs.items.is_empty() {
        println!("(no CI runs for this commit)");
    }
    for run in runs.items {
        println!(
            "#{:<5}  {:<18}  {}  ({}/{} jobs finished)",
            run.id, run.status, run.workflow, run.jobs_finished, run.jobs_total
        );
    }
    Ok(())
}

fn queue_list(options: QueueListOptions) -> Result<()> {
    let api = Api::for_host(options.repo.host.host.as_deref())?;
    let mut url = api.repo_url(&options.repo.repository, &["merge-queue"]);
    if let Some(branch) = options.branch {
        required(&branch, "--branch requires a branch name")?;
        url.query_pairs_mut().append_pair("branch", &branch);
        let entries: Vec<QueueEntry> = api.get(url)?;
        if entries.is_empty() {
            eprintln!("(no merge queue entries for {branch})");
        }
        for entry in entries {
            print_queue_entry(entry);
        }
    } else {
        let settings: Vec<QueueSetting> = api.get(url)?;
        if settings.is_empty() {
            eprintln!("(no merge queues configured)");
        }
        for setting in settings {
            println!("{:<24}  {}", setting.branch, setting.workflow);
            if let Some(job) = setting.dependency_scan_job {
                println!("  Dependency scan job {job}");
            }
            if let Some(job) = setting.sast_scan_job {
                println!("  SAST scan job {job}");
            }
        }
    }
    Ok(())
}

fn queue_add(options: NumberOptions) -> Result<()> {
    let api = options.api()?;
    let entry: QueueEntry = api.put(options.url(&api, "pulls", &["merge-queue"]))?;
    print_queue_entry(entry);
    Ok(())
}

fn queue_remove(options: NumberOptions) -> Result<()> {
    let api = options.api()?;
    api.delete(options.url(&api, "pulls", &["merge-queue"]))?;
    println!("Removed PR #{} from the merge queue", options.number);
    Ok(())
}

fn print_queue_entry(entry: QueueEntry) {
    print!(
        "Queue #{}  PR #{}  {:<10}  {}",
        entry.id, entry.pr_number, entry.status, entry.target_branch
    );
    if let Some(id) = entry.pipeline_id {
        print!("  pipeline #{id}");
    }
    if let Some(sha) = entry.candidate_sha {
        print!("  candidate {}", short_sha(&sha));
    }
    println!();
    if let Some(reason) = entry.reason {
        println!("  {reason}");
    }
}

fn full_sha(value: &str) -> Result<String, &'static str> {
    if matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(value.to_ascii_lowercase())
    } else {
        Err("expected a full commit SHA")
    }
}

pub(crate) fn short_sha(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}
