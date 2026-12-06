use std::time::Duration;

use anyhow::Result;
use clap::{ArgAction, Args};
use serde::Deserialize;
use serde_json::json;

use crate::{HostOption, client::Api};

#[derive(Args)]
pub(crate) struct Options {
    #[arg(value_name = "GITHUB-ORG-OR-USER")]
    org: String,
    /// GitHub token for private repositories or a higher API rate limit.
    #[arg(long, default_value = "", hide_default_value = true)]
    token: String,
    /// Destination namespace, defaulting to the signed-in user.
    #[arg(long, default_value = "", hide_default_value = true)]
    target_namespace: String,
    /// Include private repositories.
    #[arg(long, action = ArgAction::Set, num_args = 0..=1, require_equals = true, default_value_t = false, default_missing_value = "true")]
    include_private: bool,
    /// Include forks.
    #[arg(long, action = ArgAction::Set, num_args = 0..=1, require_equals = true, default_value_t = false, default_missing_value = "true")]
    include_forks: bool,
    /// Include archived repositories.
    #[arg(long, action = ArgAction::Set, num_args = 0..=1, require_equals = true, default_value_t = false, default_missing_value = "true")]
    include_archived: bool,
    /// Only import repositories whose names begin with this prefix.
    #[arg(long, default_value = "", hide_default_value = true)]
    name_prefix: String,
    /// Preview matching repositories without queuing imports.
    #[arg(long, action = ArgAction::Set, num_args = 0..=1, require_equals = true, default_value_t = false, default_missing_value = "true")]
    dry_run: bool,
    #[command(flatten)]
    host: HostOption,
}

#[derive(Deserialize)]
struct ImportSummary {
    discovered: i64,
    queued: i64,
    items: Option<Vec<ImportItem>>,
    #[serde(default)]
    note: String,
}

#[derive(Deserialize)]
struct ImportItem {
    name: String,
    status: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    import_id: i64,
}

pub(crate) fn run(options: Options) -> Result<()> {
    let api = Api::for_host(options.host.host.as_deref())?;
    let summary: ImportSummary = api.post_with_timeout(
        api.url(&["api", "import-from-github"]),
        &json!({
            "org": options.org,
            "token": options.token,
            "target_namespace": options.target_namespace,
            "include_private": options.include_private,
            "include_forks": options.include_forks,
            "include_archived": options.include_archived,
            "name_prefix": options.name_prefix,
            "dry_run": options.dry_run,
        }),
        Duration::from_secs(90),
    )?;

    println!(
        "Discovered: {}   Queued: {}",
        summary.discovered, summary.queued
    );
    println!();
    for item in summary.items.unwrap_or_default() {
        let reason = if item.reason.is_empty() {
            String::new()
        } else {
            format!(" ({})", item.reason)
        };
        let id = if item.import_id > 0 {
            format!("  import_id={}", item.import_id)
        } else {
            String::new()
        };
        println!("  {:<9}  {:<40}{reason}{id}", item.status, item.name);
    }
    if !summary.note.is_empty() {
        println!();
        eprintln!("{}", summary.note);
    }
    Ok(())
}
