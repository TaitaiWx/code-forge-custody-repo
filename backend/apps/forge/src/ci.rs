mod logs;

use std::{
    io::{self, Read},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use reqwest::{StatusCode, header::HeaderMap};
use serde::Deserialize;
use serde_json::json;

use crate::{
    HostOption, RepoOption,
    client::{self, Api},
    pr::short_sha,
};

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Show up to ten recent pipelines.
    Status(StatusOptions),
    /// Show jobs for a pipeline.
    Jobs(PipelineOptions),
    /// Dispatch workflows for a branch.
    #[command(visible_alias = "dispatch")]
    Run(RunOptions),
    /// Cancel a pipeline.
    Cancel(PipelineOptions),
    /// Retry a pipeline at its original commit.
    #[command(visible_alias = "rerun")]
    Retry(PipelineOptions),
    /// Start a job waiting for a manual trigger.
    TriggerJob(TriggerJobOptions),
    /// Show or follow a job's logs.
    Logs(logs::Options),
    /// List a pipeline's artifacts.
    Artifacts(PipelineOptions),
    /// Download an artifact to a new local file.
    Download(DownloadOptions),
}

#[derive(Args)]
pub(crate) struct StatusOptions {
    #[command(flatten)]
    repo: RepoOption,
    /// Filter by branch, tag, or commit SHA.
    #[arg(long = "ref")]
    reference: Option<String>,
}

#[derive(Args)]
pub(crate) struct PipelineOptions {
    #[command(flatten)]
    repo: RepoOption,
    #[arg(value_parser = clap::value_parser!(i64).range(1..))]
    pipeline_id: i64,
}

#[derive(Args)]
pub(crate) struct RunOptions {
    #[command(flatten)]
    repo: RepoOption,
    /// Branch name. Defaults to the repository's default branch.
    #[arg(long)]
    branch: Option<String>,
}

#[derive(Args)]
pub(crate) struct TriggerJobOptions {
    #[command(flatten)]
    pipeline: PipelineOptions,
    #[arg(value_parser = clap::value_parser!(i64).range(1..))]
    job_id: i64,
}

#[derive(Args)]
pub(crate) struct DownloadOptions {
    #[command(flatten)]
    host: HostOption,
    #[arg(value_parser = clap::value_parser!(i64).range(1..))]
    artifact_id: i64,
    /// Destination file path. The parent directory must exist.
    #[arg(short, long, value_name = "PATH")]
    output: PathBuf,
}

#[derive(Deserialize)]
struct Pipeline {
    id: i64,
    status: String,
    #[serde(rename = "ref")]
    reference: String,
    commit_sha: String,
    created_at: String,
}

#[derive(Deserialize)]
struct Job {
    id: i64,
    name: String,
    status: String,
    #[serde(default)]
    exit_code: i64,
    #[serde(default)]
    image: String,
}

#[derive(Deserialize)]
struct PipelineDetail {
    jobs: Option<Vec<Job>>,
}

#[derive(Deserialize)]
struct PipelineStatus {
    pipeline: Pipeline,
}

#[derive(Deserialize)]
struct DispatchResponse {
    pipeline_id: i64,
}

#[derive(Deserialize)]
struct RetryResponse {
    new_pipeline_id: i64,
}

#[derive(Deserialize)]
struct Artifact {
    id: i64,
    name: String,
    size: i64,
    job_id: i64,
}

pub(crate) fn run(command: Command) -> Result<()> {
    match command {
        Command::Status(options) => status(options),
        Command::Jobs(options) => jobs(options),
        Command::Run(options) => dispatch(options),
        Command::Cancel(options) => cancel(options),
        Command::Retry(options) => retry(options),
        Command::TriggerJob(options) => trigger_job(options),
        Command::Logs(options) => logs::run(options),
        Command::Artifacts(options) => artifacts(options),
        Command::Download(options) => download(options),
    }
}

fn status(options: StatusOptions) -> Result<()> {
    let api = Api::for_host(options.repo.host.host.as_deref())?;
    let mut url = api.repo_url(&options.repo.repository, &["pipelines"]);
    let reference = options
        .reference
        .as_deref()
        .filter(|reference| !reference.is_empty());
    if let Some(reference) = reference {
        // Existing servers accept a limit but do not apply the ref query.
        url.query_pairs_mut()
            .append_pair("ref", reference)
            .append_pair("limit", "200");
    }
    let pipelines = api.get::<Option<Vec<Pipeline>>>(url)?.unwrap_or_default();
    let mut matching = pipelines
        .iter()
        .filter(|pipeline| reference.is_none_or(|reference| pipeline.matches_ref(reference)))
        .take(10)
        .peekable();
    if matching.peek().is_none() {
        eprintln!("(no pipelines)");
    }
    for pipeline in matching {
        println!(
            "#{:<5}  {:<9}  {:<12}  {}  {}",
            pipeline.id,
            pipeline.status,
            pipeline.reference,
            short_sha(&pipeline.commit_sha),
            pipeline.created_at
        );
    }
    Ok(())
}

impl Pipeline {
    fn matches_ref(&self, reference: &str) -> bool {
        if self.reference == reference || self.commit_sha == reference {
            return true;
        }
        ["refs/heads/", "refs/tags/"].into_iter().any(|prefix| {
            self.reference.strip_prefix(prefix) == Some(reference)
                || reference.strip_prefix(prefix) == Some(self.reference.as_str())
        })
    }
}

fn jobs(options: PipelineOptions) -> Result<()> {
    let api = Api::for_host(options.repo.host.host.as_deref())?;
    let id = options.pipeline_id.to_string();
    let jobs = match api
        .get::<PipelineDetail>(api.repo_url(&options.repo.repository, &["pipelines", &id]))
    {
        Ok(detail) => detail.jobs,
        Err(error) if client::not_found(&error) => {
            match api.get::<Option<Vec<Job>>>(
                api.repo_url(&options.repo.repository, &["pipelines", &id, "jobs"]),
            ) {
                Err(fallback) if client::not_found(&fallback) => return Err(error),
                result => result?,
            }
        }
        Err(error) => return Err(error),
    }
    .unwrap_or_default();

    for job in jobs {
        let exit = match job.status.as_str() {
            "failure" | "success" => format!(" (exit {})", job.exit_code),
            _ => String::new(),
        };
        println!(
            "#{:<5}  {:<12}  {:<20}  {}{exit}",
            job.id, job.status, job.image, job.name
        );
    }
    Ok(())
}

fn dispatch(options: RunOptions) -> Result<()> {
    ensure!(
        options
            .branch
            .as_ref()
            .is_none_or(|branch| !branch.trim().is_empty()),
        "branch name cannot be empty"
    );
    let api = Api::for_host(options.repo.host.host.as_deref())?;
    let url = api.repo_url(&options.repo.repository, &["pipelines", "dispatch"]);
    let response: DispatchResponse = api.post(url, &json!({ "branch": options.branch }))?;
    println!("Dispatched pipeline #{}", response.pipeline_id);
    Ok(())
}

fn cancel(options: PipelineOptions) -> Result<()> {
    let api = Api::for_host(options.repo.host.host.as_deref())?;
    let id = options.pipeline_id.to_string();
    let url = api.repo_url(&options.repo.repository, &["pipelines", &id, "cancel"]);
    api.post_empty(url, &json!({}))?;
    let status: PipelineStatus =
        api.get(api.repo_url(&options.repo.repository, &["pipelines", &id]))?;
    println!("Pipeline #{id}: {}", status.pipeline.status);
    Ok(())
}

fn retry(options: PipelineOptions) -> Result<()> {
    let api = Api::for_host(options.repo.host.host.as_deref())?;
    let id = options.pipeline_id.to_string();
    let url = api.repo_url(&options.repo.repository, &["pipelines", &id, "retry"]);
    let response: RetryResponse = api.post(url, &json!({}))?;
    println!("Retried pipeline #{id} as #{}", response.new_pipeline_id);
    Ok(())
}

fn trigger_job(options: TriggerJobOptions) -> Result<()> {
    let repo = &options.pipeline.repo;
    let api = Api::for_host(repo.host.host.as_deref())?;
    let pipeline_id = options.pipeline.pipeline_id.to_string();
    let job_id = options.job_id.to_string();
    let url = api.repo_url(
        &repo.repository,
        &["pipelines", &pipeline_id, "jobs", &job_id, "trigger"],
    );
    api.post_empty(url, &json!({}))?;
    println!("Triggered job #{job_id} in pipeline #{pipeline_id}");
    Ok(())
}

fn artifacts(options: PipelineOptions) -> Result<()> {
    let api = Api::for_host(options.repo.host.host.as_deref())?;
    let id = options.pipeline_id.to_string();
    let url = api.repo_url(&options.repo.repository, &["pipelines", &id, "artifacts"]);
    let artifacts = api.get::<Option<Vec<Artifact>>>(url)?.unwrap_or_default();
    if artifacts.is_empty() {
        eprintln!("(no artifacts)");
    }
    for artifact in artifacts {
        println!(
            "#{:<5}  job #{:<5}  {} bytes  {:?}",
            artifact.id, artifact.job_id, artifact.size, artifact.name
        );
    }
    Ok(())
}

fn download(options: DownloadOptions) -> Result<()> {
    let api = Api::for_host(options.host.host.as_deref())?;
    let id = options.artifact_id.to_string();
    let url = api.url(&["api", "ci", "artifacts", "download", &id]);
    let mut response = api.get_response(url, HeaderMap::new())?;
    ensure!(
        response.status() == StatusCode::OK
            && response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .is_some_and(|value| value == "application/octet-stream"),
        "unexpected response for artifact #{id}"
    );
    let size = response.content_length().context("missing artifact size")?;
    save_artifact(&mut response, size, &options.output)?;
    println!("Downloaded artifact #{id} to {}", options.output.display());
    Ok(())
}

fn save_artifact(mut source: impl Read, size: u64, path: &Path) -> Result<()> {
    ensure!(path.file_name().is_some(), "output must be a file path");
    match path.symlink_metadata() {
        Ok(_) => anyhow::bail!("output already exists: {}", path.display()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("inspect {}", path.display())),
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("create temporary file in {}", parent.display()))?;
    let copied = io::copy(&mut source, &mut temp).context("stream artifact download")?;
    ensure!(
        copied == size,
        "artifact size mismatch: expected {size} bytes, received {copied}"
    );
    temp.as_file()
        .sync_all()
        .context("sync downloaded artifact")?;
    temp.persist_noclobber(path)
        .with_context(|| format!("save artifact to {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use crate::Cli;

    #[test]
    fn parses_follow_with_a_starting_sequence() {
        assert!(
            Cli::try_parse_from([
                "forge", "ci", "logs", "org/repo", "8", "--follow", "--from", "12",
            ])
            .is_ok()
        );
    }

    #[test]
    fn searches_history_from_a_sequence_without_following() {
        let mut args = vec![
            "forge",
            "ci",
            "logs",
            "org/repo",
            "8",
            "--search",
            "build failed",
            "--from",
            "12",
        ];
        assert!(Cli::try_parse_from(&args).is_ok());
        args.push("--follow");
        assert!(Cli::try_parse_from(args).is_err());
    }

    #[test]
    fn requires_an_explicit_artifact_destination() {
        assert!(Cli::try_parse_from(["forge", "ci", "download", "12"]).is_err());
        assert!(
            Cli::try_parse_from(["forge", "ci", "download", "12", "--output", "artifact.zip",])
                .is_ok()
        );
    }

    #[test]
    fn artifact_download_leaves_only_complete_new_files() {
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("artifact.bin");

        assert!(super::save_artifact(b"short".as_slice(), 7, &output).is_err());
        assert_eq!(directory.path().read_dir().unwrap().count(), 0);

        super::save_artifact(b"original".as_slice(), 8, &output).unwrap();
        assert!(super::save_artifact(b"replace".as_slice(), 7, &output).is_err());
        assert_eq!(std::fs::read(output).unwrap(), b"original");
        assert_eq!(directory.path().read_dir().unwrap().count(), 1);
    }
}
