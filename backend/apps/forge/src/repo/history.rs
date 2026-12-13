use std::{
    io::{self, BufReader, Read, Seek},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    RepoOption, Repository,
    client::{Api, endpoint},
};

#[derive(Args)]
pub(crate) struct Options {
    /// Source on github.com, using the active gh credentials.
    #[arg(long, value_name = "OWNER/REPO")]
    github: String,
    #[command(flatten)]
    destination: RepoOption,
    /// Preview source counts without writing or downloading assets.
    #[arg(long)]
    dry_run: bool,
    /// Limit release history to this tag. Discussions are still included.
    #[arg(long)]
    release_tag: Option<String>,
}

fn github(path: &str) -> Command {
    let mut gh = Command::new("gh");
    gh.args(["api", "--hostname", "github.com", path])
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null());
    gh
}

fn records(path: &str, mut visit: impl FnMut(Value) -> Result<()>) -> Result<()> {
    let mut child = github(path)
        .args(["--paginate", "--jq", ".[] | @json"])
        .stdout(Stdio::piped())
        .spawn()
        .context("start gh api")?;
    let reader = BufReader::new(child.stdout.take().context("missing gh output")?);
    let result = serde_json::Deserializer::from_reader(reader)
        .into_iter::<Value>()
        .try_for_each(|entry| visit(entry?));
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result.with_context(|| format!("import {path}"))?;
    ensure!(status.success(), "gh api failed for {path}");
    Ok(())
}

fn text<'a>(row: &'a Value, key: &str) -> Result<&'a str> {
    row[key]
        .as_str()
        .with_context(|| format!("missing GitHub field {key}"))
}

fn convert(source: &str, kind: &str, row: &Value) -> Result<Option<Value>> {
    let mut item = json!({
        "author": row["user"]["login"].as_str().or(row["author"]["login"].as_str()).unwrap_or("ghost"),
        "created_at": row["created_at"], "updated_at": row["updated_at"], "body": row["body"],
        "id": row["id"],
    });
    match kind {
        "issues" | "pulls" => {
            if kind == "issues" && !row["pull_request"].is_null() {
                return Ok(None);
            }
            item["kind"] = "issue".into();
            item["title"] = row["title"].clone();
            item["number"] = row["number"].clone();
            item["closed_at"] = row["closed_at"].clone();
            if kind == "pulls" {
                let head = &row["head"];
                let branch = text(head, "ref")?;
                let local = head["repo"]["full_name"]
                    .as_str()
                    .is_some_and(|repo| repo.eq_ignore_ascii_case(source));
                let label = if local {
                    branch.to_owned()
                } else {
                    format!(
                        "{}:{branch}",
                        head["user"]["login"].as_str().unwrap_or("ghost")
                    )
                };
                let merged = if row["merged_at"].is_null() {
                    None
                } else {
                    Some(text(row, "merge_commit_sha")?)
                };
                item["pull"] = json!({"head":label, "base":row["base"]["ref"],
                    "base_sha":row["base"]["sha"], "head_sha":head["sha"],
                    "draft":row["draft"].as_bool().unwrap_or(false), "merge_commit":merged});
            }
        }
        "issues/comments" | "pulls/comments" => {
            let inline = kind == "pulls/comments";
            let url = text(
                row,
                if inline {
                    "pull_request_url"
                } else {
                    "issue_url"
                },
            )?;
            let number = url
                .rsplit('/')
                .next()
                .context("missing issue number")?
                .parse::<i64>()?;
            item["kind"] = "comment".into();
            item["number"] = number.into();
            item["inline"] = inline.into();
            if inline {
                let path = text(row, "path")?;
                let line = row["original_line"]
                    .as_u64()
                    .map(|n| format!(":{n}"))
                    .unwrap_or_default();
                item["body"] = format!("`{path}{line}`\n\n{}", text(row, "body")?).into();
            }
        }
        "releases" => {
            item["kind"] = "release".into();
            item["tag"] = row["tag_name"].clone();
            for key in ["name", "draft", "prerelease"] {
                item[key] = row[key].clone();
            }
        }
        _ => bail!("unknown GitHub collection"),
    }
    Ok(Some(item))
}

#[derive(Deserialize)]
struct Batch {
    inserted: usize,
    existing: usize,
}

struct Import<'a> {
    api: &'a Api,
    dest: &'a Repository,
    source: &'a str,
    dry_run: bool,
    inserted: usize,
    existing: usize,
    assets: usize,
}

impl Import<'_> {
    fn batch(&mut self, entries: &[Value]) -> Result<()> {
        if self.dry_run || entries.is_empty() {
            return Ok(());
        }
        let result: Batch = self.api.post(
            self.api.repo_url(self.dest, &["import", "github-history"]),
            &json!({"source":self.source,"items":entries}),
        )?;
        ensure!(
            result.inserted + result.existing == entries.len(),
            "incomplete history batch"
        );
        self.inserted += result.inserted;
        self.existing += result.existing;
        Ok(())
    }

    fn release(&mut self, row: &Value) -> Result<()> {
        let tag = text(row, "tag_name")?;
        let id = row["id"].as_u64().context("missing release ID")?;
        let saved: Value = if self.dry_run {
            Value::Null
        } else {
            self.api
                .get(self.api.repo_url(self.dest, &["releases", tag]))?
        };
        let path = format!("repos/{}/releases/{id}/assets?per_page=100", self.source);
        records(&path, |asset| {
            let name = text(&asset, "name")?;
            let size = asset["size"].as_u64().context("missing asset size")?;
            ensure!(
                !name.is_empty() && !matches!(name, "." | "..") && !name.contains(['/', '\\']),
                "invalid asset name"
            );
            if !self.dry_run {
                let exists = saved["assets"]
                    .as_array()
                    .is_some_and(|assets| assets.iter().any(|a| a["name"] == name));
                self.asset(tag, name, size, &asset, exists)
                    .with_context(|| format!("release {tag} asset {name}"))?;
            }
            self.assets += 1;
            Ok(())
        })
    }

    fn asset(&self, tag: &str, name: &str, size: u64, asset: &Value, exists: bool) -> Result<()> {
        let id = asset["id"].as_u64().context("missing asset ID")?;
        let published = asset["digest"]
            .as_str()
            .and_then(|s| s.strip_prefix("sha256:"));
        let expected = if let Some(hash) = published.filter(|_| exists) {
            hash.to_owned()
        } else {
            let path = format!("repos/{}/releases/assets/{id}", self.source);
            let mut file = tempfile::tempfile()?;
            let status = github(&path)
                .args(["-H", "Accept: application/octet-stream"])
                .stdout(Stdio::from(file.try_clone()?))
                .status()?;
            ensure!(
                status.success() && file.metadata()?.len() == size,
                "GitHub asset download failed or incomplete"
            );
            file.rewind()?;
            let hash = digest(&mut file, size)?;
            ensure!(
                published.is_none_or(|s| s == hash),
                "GitHub asset digest mismatch"
            );
            if !exists {
                file.rewind()?;
                self.api.upload(
                    self.api
                        .repo_url(self.dest, &["releases", tag, "assets", name]),
                    file,
                    asset["content_type"]
                        .as_str()
                        .unwrap_or("application/octet-stream"),
                )?;
            }
            hash
        };
        let actual: Value = self.api.get_with_timeout(
            self.api
                .repo_url(self.dest, &["releases", tag, "assets", name, "digest"]),
            std::time::Duration::from_secs(1800),
        )?;
        ensure!(
            actual["size"] == size && actual["sha256"] == expected,
            "Forge asset digest mismatch, no overwrite attempted"
        );
        Ok(())
    }
}

fn digest(mut reader: impl Read, size: u64) -> Result<String> {
    let mut sha = Sha256::new();
    ensure!(
        io::copy(&mut reader, &mut sha)? == size,
        "asset size mismatch"
    );
    Ok(format!("{:x}", sha.finalize()))
}

pub(super) fn run(options: Options) -> Result<()> {
    let source = &options.github;
    ensure!(
        source.split('/').count() == 2
            && source.split('/').all(|s| !matches!(s, "" | "." | "..")
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))),
        "invalid GitHub owner/repository"
    );
    let dest = &options.destination.repository;
    let api = Api::for_host(options.destination.host.host.as_deref())?;
    let repo: Value = api.get(api.repo_url(dest, &[]))?;
    ensure!(
        repo["can_admin"] == true && repo["is_archived"] != true,
        "active Forge repository administrator required"
    );
    let meta = github(&format!("repos/{source}"))
        .output()
        .context("gh CLI required")?;
    ensure!(meta.status.success(), "cannot read GitHub source");
    let info: Value = serde_json::from_slice(&meta.stdout)?;
    ensure!(
        text(&info, "full_name")?.eq_ignore_ascii_case(source),
        "use canonical GitHub repository name"
    );
    ensure!(
        info["visibility"] == "public" || repo["is_private"] == true,
        "private GitHub history requires a private Forge destination"
    );
    let mut selected_release = if let Some(tag) = &options.release_tag {
        ensure!(
            !matches!(tag.as_str(), "" | "." | ".."),
            "invalid release tag"
        );
        let url = endpoint(
            &reqwest::Url::parse("https://api.github.com/")?,
            &[
                "repos",
                text(&info["owner"], "login")?,
                text(&info, "name")?,
                "releases",
                "tags",
                tag,
            ],
        );
        let response = github(url.path().trim_start_matches('/')).output()?;
        ensure!(
            response.status.success(),
            "requested release tag unavailable"
        );
        let release: Value = serde_json::from_slice(&response.stdout)?;
        ensure!(text(&release, "tag_name")? == tag, "unexpected release tag");
        Some(release)
    } else {
        None
    };
    let mut import = Import {
        api: &api,
        dest,
        source,
        dry_run: options.dry_run,
        inserted: 0,
        existing: 0,
        assets: 0,
    };
    for kind in [
        "issues",
        "pulls",
        "issues/comments",
        "pulls/comments",
        "releases",
    ] {
        let mut path = format!("repos/{source}/{kind}?per_page=25");
        if matches!(kind, "issues" | "pulls") {
            path.push_str("&state=all&sort=created&direction=asc");
        }
        let mut page = Vec::new();
        let mut count = 0;
        let mut consume = |row: Value| -> Result<()> {
            if let Some(item) = convert(source, kind, &row)? {
                count += 1;
                if kind == "releases" {
                    import.batch(&[item])?;
                    import.release(&row)?;
                } else {
                    page.push(item);
                    if page.len() == 10 {
                        import.batch(&page)?;
                        page.clear();
                    }
                }
            }
            Ok(())
        };
        if kind == "releases"
            && let Some(row) = selected_release.take()
        {
            consume(row)?;
        } else {
            records(&path, consume)?;
        }
        import.batch(&page)?;
        println!("{kind}: {count}");
    }
    if options.dry_run {
        println!("Dry run, {} assets, no writes", import.assets);
    } else {
        println!(
            "Inserted {}, existing {}, verified assets {}",
            import.inserted, import.existing, import.assets
        );
    }
    Ok(())
}
