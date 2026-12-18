use crate::{
    Config,
    artifact::{self, LIMIT},
    client, valid_hash,
};
use anyhow::{Context, Result, ensure};
use reqwest::{Client, RequestBuilder};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeMap, path::Path, time::Duration};
use tokio::io::{AsyncWriteExt, BufWriter};

const BACKEND: &str = ".forge/workflow.yaml";
const WEB: &str = ".forge/workflows/web.yaml";

#[derive(PartialEq, Deserialize, Debug)]
pub struct Run {
    pub id: u64,
    pub commit_sha: String,
    pub status: String,
    pub workflow: String,
    trigger: String,
    #[serde(rename = "ref")]
    reference: String,
    workflow_sha: Option<String>,
}
impl Run {
    pub fn web(&self) -> bool {
        self.workflow == WEB
    }
}
#[derive(PartialEq, Default)]
pub struct Snapshot {
    pub head: String,
    pub backend: Option<Run>,
    pub web: Option<Run>,
}
#[derive(Deserialize)]
pub struct Artifact {
    id: u64,
    size: u64,
    name: String,
    job_id: u64,
    #[serde(skip)]
    signature: Option<Box<Artifact>>,
}

pub struct Api {
    http: Client,
    base: String,
    repo: String,
    token: String,
    owner: String,
    name: String,
}
impl Api {
    pub fn new(c: &Config, token: &str) -> Result<Self> {
        let base = format!("http://127.0.0.1:{}", c.http_port);
        let repo = format!("/api/repos/{}/{}", c.owner, c.repository);
        Ok(Self {
            http: client().build()?,
            base,
            repo,
            token: token.into(),
            owner: c.owner.clone(),
            name: c.repository.clone(),
        })
    }
    pub async fn live(&self) -> bool {
        async {
            let r = self
                .http
                .get(format!("{}/livez", self.base))
                .timeout(Duration::from_secs(2))
                .send()
                .await?;
            Ok::<_, reqwest::Error>(r.status() == 200 && r.bytes().await?.as_ref() == b"ok\n")
        }
        .await
        .unwrap_or(false)
    }
    pub async fn ready(&self) -> bool {
        async {
            let r = self
                .http
                .get(format!("{}/readyz", self.base))
                .timeout(Duration::from_secs(1))
                .send()
                .await?;
            Ok::<_, reqwest::Error>(
                r.status() == 200 && r.json::<Value>().await?["status"] == "ready",
            )
        }
        .await
        .unwrap_or(false)
    }
    pub async fn verify_revision(&self, revision: &str) -> Result<()> {
        ensure!(valid_hash(revision), "expected a full server commit");
        let health: Value = self
            .http
            .get(format!("{}/api/health", self.base))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        ensure!(
            health["status"] == "ok" && health["version"] == revision,
            "live server does not match revision {revision}"
        );
        Ok(())
    }
    pub async fn verify_home(&self, web: &Path) -> Result<()> {
        use tokio::io::{AsyncReadExt, BufReader};
        let mut html = BufReader::new(tokio::fs::File::open(web.join("current/index.html")).await?);
        let mut response = self.http.get(&self.base).send().await?;
        ensure!(response.status() == 200, "homepage unavailable");
        let mut buffer = [0; 16384];
        let mut received = false;
        while let Some(chunk) = response.chunk().await? {
            for bytes in chunk.chunks(buffer.len()) {
                received = true;
                let local = &mut buffer[..bytes.len()];
                html.read_exact(local).await?;
                ensure!(local == bytes, "unexpected Web release");
            }
        }
        ensure!(
            received && html.read(&mut buffer).await? == 0,
            "incomplete homepage"
        );
        Ok(())
    }
    fn get(&self, path: &str) -> RequestBuilder {
        self.http
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }
    async fn repo<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let r = self
            .get(&format!("{}{path}", self.repo))
            .send()
            .await?
            .error_for_status()?;
        ensure!(r.status() == 200, "unexpected Forge response");
        Ok(r.json().await?)
    }
    pub async fn snapshot(&self) -> Result<Snapshot> {
        let branches: Value = self.repo("/branches?page=1&per_page=1&focus=main").await?;
        let head = branches["focus"]["commit"]
            .as_str()
            .context("missing main")?;
        ensure!(
            branches["focus"]["name"] == "main" && valid_hash(head),
            "invalid main"
        );
        let mut snapshot = Snapshot {
            head: head.into(),
            ..Default::default()
        };
        let mut before = None;
        while snapshot.backend.is_none() || snapshot.web.is_none() {
            let mut query = self.get("/api/pipelines").query(&[
                ("owner", self.owner.as_str()),
                ("repository", self.name.as_str()),
                ("limit", "25"),
            ]);
            if let Some(cursor) = before {
                query = query.query(&[("before", cursor)])
            }
            let page = query
                .send()
                .await?
                .error_for_status()?
                .json::<Value>()
                .await?;
            for item in page["items"].as_array().context("missing history items")? {
                if item["trigger"] != "push" || item["ref"] != "main" {
                    continue;
                }
                let slot = match item["workflow"].as_str() {
                    Some(BACKEND) => &mut snapshot.backend,
                    Some(WEB) => &mut snapshot.web,
                    _ => continue,
                };
                if slot.is_some() {
                    continue;
                }
                ensure!(
                    item["owner"] == self.owner && item["repository"] == self.name,
                    "unexpected source repository"
                );
                let run: Run = serde_json::from_value(item.clone())?;
                ensure!(
                    run.id > 0 && valid_hash(&run.commit_sha),
                    "invalid pipeline"
                );
                *slot = Some(run);
            }
            let Some(next) = page["next"].as_u64().filter(|n| *n > 0) else {
                break;
            };
            ensure!(before.is_none_or(|b| next < b), "invalid pipeline cursor");
            before = Some(next);
        }
        Ok(snapshot)
    }
    async fn tree(&self, sha: &str, path: &str) -> Result<BTreeMap<String, String>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Entry {
            name: String,
            hash: String,
        }
        let list: Vec<Entry> = self.repo(&format!("/tree/{sha}/{path}")).await?;
        Ok(list.into_iter().map(|e| (e.name, e.hash)).collect())
    }
    pub async fn migrations_match(&self, deployed: &str, revision: &str) -> Result<bool> {
        ensure!(
            valid_hash(deployed) && valid_hash(revision),
            "invalid server commit"
        );
        let path = "backend/crates/forged-store/migrations";
        let (current, candidate) =
            tokio::try_join!(self.tree(deployed, path), self.tree(revision, path))?;
        postgres_matches(&current, &candidate)
    }
    async fn inputs(&self, revision: &str, run: &Run) -> Result<BTreeMap<String, String>> {
        let (dir, name) = run.workflow.rsplit_once('/').context("invalid workflow")?;
        let source = self
            .tree(revision, dir)
            .await?
            .remove(name)
            .context("missing workflow")?;
        let mut files = if run.web() {
            self.tree(revision, "web").await?
        } else {
            self.tree(revision, "backend").await?
        };
        files.remove(if run.web() { "e2e" } else { "tests" });
        files.insert(run.workflow.clone(), source);
        if !run.web() {
            let mut resources = self.tree(revision, "resources").await?;
            for key in ["api", "systemd"] {
                files.insert(
                    format!("resources/{key}"),
                    resources.remove(key).context("missing resource")?,
                );
            }
        }
        Ok(files)
    }
    pub async fn approved(&self, head: &str, run: &Run) -> Result<Option<Artifact>> {
        if run.status != "success"
            || (run.commit_sha != head
                && self.inputs(head, run).await? != self.inputs(&run.commit_sha, run).await?)
        {
            return Ok(None);
        }
        let path = format!("/pipelines/{}", run.id);
        let detail: Value = self.repo(&path).await?;
        ensure!(
            serde_json::from_value::<Run>(detail["pipeline"].clone())? == *run,
            "pipeline changed"
        );
        let jobs = detail["jobs"].as_array().context("missing jobs")?;
        let job = |name: &str| -> Result<u64> {
            let mut matches = jobs.iter().filter(|j| j["name"] == name);
            let j = matches.next().context("missing build job")?;
            ensure!(
                matches.next().is_none() && j["status"] == "success",
                "unverified job {name}"
            );
            j["id"].as_u64().context("missing build job id")
        };
        let (name, id) = if run.web() {
            ("forge-web", job("web")?)
        } else {
            job("verify")?;
            ("forge-linux-amd64", job("binaries")?)
        };
        let list: Vec<Artifact> = self.repo(&format!("{path}/artifacts")).await?;
        let mut artifacts = list.iter().filter(|a| a.name == name && a.job_id == id);
        let artifact = artifacts.next().context("missing deployment artifact")?;
        ensure!(
            artifacts.next().is_none() && artifact.id > 0 && (1..=LIMIT).contains(&artifact.size),
            "invalid deployment artifact"
        );
        let sig_name = format!("{name}.sig");
        let mut matching = list
            .into_iter()
            .filter(|a| a.job_id == id && (a.name == name || a.name == sig_name));
        let mut item = matching.next().context("missing artifact")?;
        let mut signature = matching.next().context("missing detached signature")?;
        if item.name != name {
            std::mem::swap(&mut item, &mut signature);
        }
        ensure!(
            matching.next().is_none()
                && signature.name == sig_name
                && signature.id > 0
                && (1..=8192).contains(&signature.size),
            "invalid signature artifact"
        );
        item.signature = Some(Box::new(signature));
        Ok(Some(item))
    }
    async fn download(&self, archive: &Path, a: &Artifact) -> Result<()> {
        let mut r = self
            .get(&format!("/api/ci/artifacts/download/{}", a.id))
            .timeout(Duration::from_secs(60))
            .send()
            .await?
            .error_for_status()?;
        ensure!(r.status() == 200, "invalid download response");

        let mut file =
            BufWriter::with_capacity(256 * 1024, tokio::fs::File::create_new(archive).await?);
        let mut left = a.size;
        while let Some(chunk) = r.chunk().await? {
            left = left
                .checked_sub(chunk.len() as u64)
                .context("oversized artifact")?;
            file.write_all(&chunk).await?;
        }
        ensure!(left == 0, "incomplete artifact");
        file.flush().await?;
        Ok(())
    }
    pub async fn extract(&self, dir: &Path, a: &Artifact, run: &Run) -> Result<()> {
        let archive = dir.join("artifact.tar.gz");
        let sig = dir.join("manifest.sig");
        tokio::try_join!(
            self.download(&archive, a),
            self.download(&sig, a.signature.as_deref().context("missing signature")?)
        )?;
        let trusted = std::path::PathBuf::from(
            std::env::var_os("CREDENTIALS_DIRECTORY").context("missing systemd credentials")?,
        )
        .join("allowed-signers");
        let namespace = format!("forge-{}-{}-{}", a.name, a.job_id, run.commit_sha);
        let sha = run.commit_sha.clone();
        let web = run.web();
        let dir = dir.to_owned();
        tokio::task::spawn_blocking(move || {
            artifact::unpack(&archive, &dir, &sha, web)?;
            artifact::verify(&dir, &trusted, &namespace)?;
            std::fs::remove_file(archive)?;
            Ok::<_, anyhow::Error>(())
        })
        .await?
    }
}

fn postgres_matches(
    current: &BTreeMap<String, String>,
    candidate: &BTreeMap<String, String>,
) -> Result<bool> {
    let [old, new] =
        [current, candidate].map(|entries| entries.get("postgres").filter(|hash| valid_hash(hash)));
    Ok(old.context("missing deployed PostgreSQL migration tree")?
        == new.context("missing candidate PostgreSQL migration tree")?)
}

#[test]
fn postgres_release_requires_matching_migration_content() -> Result<()> {
    let current = BTreeMap::from([("postgres".to_owned(), "a".repeat(40))]);
    let mut candidate = current.clone();
    candidate.insert("sqlite".to_owned(), "b".repeat(40));
    assert!(postgres_matches(&current, &candidate)?);
    candidate.insert("postgres".to_owned(), "c".repeat(40));
    assert!(!postgres_matches(&current, &candidate)?);
    candidate.remove("postgres");
    assert!(postgres_matches(&current, &candidate).is_err());
    candidate.insert("postgres".to_owned(), "invalid".to_owned());
    assert!(postgres_matches(&candidate, &candidate).is_err());
    Ok(())
}
