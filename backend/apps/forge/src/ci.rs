use anyhow::Result;
use clap::{Args, Subcommand};
use serde::Deserialize;

use crate::{
    RepoOption,
    client::{self, Api},
    pr::short_sha,
};

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Show up to ten recent pipelines.
    Status(StatusOptions),
    /// Show jobs for a pipeline.
    Jobs(JobsOptions),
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
pub(crate) struct JobsOptions {
    #[command(flatten)]
    repo: RepoOption,
    pipeline_id: i64,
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

pub(crate) fn run(command: Command) -> Result<()> {
    match command {
        Command::Status(options) => status(options),
        Command::Jobs(options) => jobs(options),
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

fn jobs(options: JobsOptions) -> Result<()> {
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
