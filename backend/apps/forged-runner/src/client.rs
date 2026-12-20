use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use reqwest::{Method, RequestBuilder, Response, StatusCode, Url, redirect};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;

use crate::ServiceLevel;

pub const SOURCE_BASE: &str = "x-forge-source-base";

pub type Values = BTreeMap<String, String>;

pub struct Client {
    pub base: String,
    token: String,
    http: reqwest::Client,
    managed: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Job {
    pub id: i64,
    pub pipeline_id: i64,
    pub name: String,
    pub execution_target: String,
    pub labels: Vec<String>,
    pub image: String,
    pub matrix_key: String,
    #[serde(default)]
    pub runner_service_level: i32,
    pub workflow: String,
    pub trigger: String,
    #[serde(rename = "ref")]
    pub git_ref: String,
    pub commit_sha: String,
    pub repo_id: i64,
    pub repo: Repository,
    #[serde(skip)]
    pub token: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Repository {
    pub owner: String,
    pub name: String,
}

#[derive(Serialize)]
pub struct LogLine {
    pub stream: &'static str,
    pub line: String,
}

#[derive(Debug)]
struct StatusError(StatusCode);

impl fmt::Display for StatusError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Forge responded with HTTP {}", self.0.as_u16())
    }
}

impl std::error::Error for StatusError {}

pub fn claim_expired(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<StatusError>(),
        Some(StatusError(StatusCode::GONE))
    )
}

pub fn lease_lost(error: &anyhow::Error) -> bool {
    error.downcast_ref::<StatusError>().is_some_and(|status| {
        matches!(
            status.0,
            StatusCode::NOT_FOUND
                | StatusCode::GONE
                | StatusCode::UNAUTHORIZED
                | StatusCode::FORBIDDEN
                | StatusCode::CONFLICT
        )
    })
}

pub fn parse_url(input: &str) -> Result<Url> {
    let url = Url::parse(input)?;
    let has_authority = input
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or_default())
        .is_some_and(|authority| !authority.is_empty() && !authority.contains('@'));
    ensure!(
        has_authority
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "URL must have a host and omit credentials, query, and fragment"
    );
    Ok(url)
}

impl Client {
    pub fn new(base: &str, token: &str, managed: bool) -> Result<Self> {
        let base = base.trim();
        let url = parse_url(base)
            .context("a server URL without credentials, query, or fragment is required")?;
        let hostname = url.host_str().unwrap_or_default();
        let loopback = hostname == "localhost"
            || hostname
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        ensure!(
            url.scheme() == "https" || url.scheme() == "http" && loopback,
            "runner connections require HTTPS except on loopback"
        );
        ensure!(
            !managed || loopback,
            "a local runner requires a loopback control endpoint"
        );
        let token = token.trim();
        ensure!(
            !token.is_empty() && !token.contains(['\r', '\n']),
            "a runner registration token is required"
        );
        let mut http = reqwest::Client::builder()
            .redirect(redirect::Policy::none())
            .connect_timeout(Duration::from_secs(30));
        if loopback {
            http = http.no_proxy();
        }
        Ok(Self {
            base: base.trim_end_matches('/').to_owned(),
            token: token.to_owned(),
            http: http.build()?,
            managed,
        })
    }

    pub fn state_key(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        if self.managed {
            // The private listener chooses a fresh port on restart. Use the
            // host's retained runner identity to recover its work directories.
            hash.update(b"forged-local-docker");
        } else {
            hash.update(&self.base);
        }
        hash.update([0]);
        hash.update(&self.token);
        hash.finalize().into()
    }

    pub async fn heartbeat(&self) -> Result<()> {
        let request = self.request(Method::POST, "/api/runners/heartbeat", None);
        let response = send(request, &[StatusCode::OK]).await?;
        let _: serde_json::Value = decode(response, 1 << 20).await?;
        Ok(())
    }

    pub async fn claim(
        &self,
        service_level: ServiceLevel,
        wait: bool,
        target: Option<&crate::platform::Platform>,
    ) -> Result<(Option<Job>, bool)> {
        #[derive(Deserialize)]
        struct Claim {
            job: Job,
            token: String,
        }
        let mut request = self
            .request(Method::POST, "/api/runners/claim", None)
            .header("X-Forge-Merge-Queue", "1")
            .header("X-Forge-Git-Sha256", "1")
            .header(
                "X-Forge-CI-Service-Level",
                (service_level as i32).to_string(),
            );
        if let Some(platform) = target {
            request = request.header("X-Forge-Execution-Target", platform.target.as_str());
            if let Some(id) = platform.trusted_repo() {
                request = request.header("X-Forge-Trusted-Repo", id.to_string());
            }
        }
        if wait {
            request = request.header("Prefer", "wait=2");
        }
        let response = send(request, &[StatusCode::OK, StatusCode::NO_CONTENT]).await?;
        if response.status() == StatusCode::NO_CONTENT {
            let waited = wait
                && response
                    .headers()
                    .get("preference-applied")
                    .is_some_and(|value| value == "wait=2");
            return Ok((None, waited));
        }
        let Claim { mut job, token } = decode(response, 1 << 20)
            .await
            .context("decode runner claim")?;
        ensure!(
            job.id > 0 && job.pipeline_id > 0 && !token.is_empty(),
            "Forge returned an incomplete job claim"
        );
        job.token = token;
        Ok((Some(job), false))
    }

    pub async fn lfs(&self, job: &Job, path: &str) -> Result<Response> {
        send(
            self.job_request(Method::GET, job, "/lfs")
                .query(&[("path", path)]),
            &[StatusCode::OK],
        )
        .await
    }

    pub async fn source(&self, job: &Job, bases: &[&str]) -> Result<Response> {
        let mut request = self.job_request(Method::GET, job, "/source");
        if !bases.is_empty() {
            request = request.header(SOURCE_BASE, bases.join(","));
        }
        let response = send(request, &[StatusCode::OK, StatusCode::NO_CONTENT]).await?;
        if let Some(value) = response.headers().get(SOURCE_BASE) {
            ensure!(
                bases.iter().any(|&sha| value == sha
                    && (response.status() == StatusCode::NO_CONTENT)
                        == sha.eq_ignore_ascii_case(&job.commit_sha)),
                "unexpected source base"
            );
        } else {
            ensure!(response.status() == StatusCode::OK, "missing source base");
        }
        Ok(response)
    }

    pub async fn workflow(&self, job: &Job) -> Result<Vec<u8>> {
        let response = send(
            self.job_request(Method::GET, job, "/workflow"),
            &[StatusCode::OK],
        )
        .await?;
        read_limit(
            response,
            1 << 20,
            "Forge returned a workflow larger than 1 MiB",
        )
        .await
    }

    pub async fn variables(&self, job: &Job) -> Result<Values> {
        #[derive(Deserialize)]
        struct Variables {
            #[serde(default)]
            secrets: Option<Values>,
        }
        let response = send(
            self.job_request(Method::GET, job, "/variables"),
            &[StatusCode::OK],
        )
        .await?;
        let variables: Variables = decode(response, 4 << 20)
            .await
            .context("decode runner variables")?;
        Ok(variables.secrets.unwrap_or_default())
    }

    pub async fn log(&self, job: &Job, lines: &[LogLine]) -> Result<()> {
        #[derive(Serialize)]
        struct Batch<'a> {
            lines: &'a [LogLine],
        }

        send(
            self.job_request(Method::POST, job, "/log")
                .json(&Batch { lines }),
            &[StatusCode::NO_CONTENT],
        )
        .await?;
        Ok(())
    }

    pub async fn status(&self, job: &Job, status: &str, exit_code: i32) -> Result<()> {
        let mut request = self.job_request(Method::POST, job, "/status");
        if status == "running" {
            request = request.header("Prefer", "wait=12");
        }
        send(
            request.json(&json!({"status": status, "exit_code": exit_code})),
            &[StatusCode::NO_CONTENT],
        )
        .await?;
        Ok(())
    }

    pub fn artifact_request(&self, job: &Job, name: &str) -> Result<RequestBuilder> {
        ensure!(
            name.len() <= 200
                && !matches!(name, "" | "." | "..")
                && !name.contains(['/', '\\', '\0', '\r', '\n']),
            "invalid artifact name"
        );
        let name = crate::actions::path_escape(name);
        Ok(self
            .http
            .put(format!("{}/api/ci/artifacts/{name}", self.base))
            .bearer_auth(&job.token))
    }

    pub fn cache_request(&self, method: Method, job: &Job, suffix: &str) -> RequestBuilder {
        self.http
            .request(
                method,
                format!("{}/api/ci/workflow-cache{suffix}", self.base),
            )
            .bearer_auth(&job.token)
    }

    fn job_request(&self, method: Method, job: &Job, suffix: &str) -> RequestBuilder {
        self.request(
            method,
            &format!("/api/runners/jobs/{}{suffix}", job.id),
            Some(&job.token),
        )
    }

    fn request(&self, method: Method, path: &str, job_token: Option<&str>) -> RequestBuilder {
        let request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.token);
        match job_token {
            Some(token) => request.header("X-Job-Token", token),
            None => request,
        }
    }
}

pub async fn send(request: RequestBuilder, expected: &[StatusCode]) -> Result<Response> {
    let response = tokio::time::timeout(Duration::from_secs(45), request.send())
        .await
        .context("Forge response header timed out")?
        .map_err(reqwest::Error::without_url)?;
    if !expected.contains(&response.status()) {
        bail!(StatusError(response.status()));
    }
    Ok(response)
}

pub async fn decode<T: DeserializeOwned>(response: Response, limit: usize) -> Result<T> {
    let bytes = read_limit(response, limit, "Forge response exceeds its size limit").await?;
    Ok(serde_json::from_slice(&bytes)?)
}

async fn read_limit(mut response: Response, limit: usize, error: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(chunk.len() <= limit - bytes.len(), "{error}");
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::{Client, Job, Method};

    #[tokio::test]
    async fn runner_job_requests_send_both_credentials_as_headers() -> anyhow::Result<()> {
        let client = Client::new("http://127.0.0.1:8080/forge", "runner-token", false)?;
        let claim = client
            .request(Method::POST, "/api/runners/claim", None)
            .build()?;
        assert_eq!(claim.url().path(), "/forge/api/runners/claim");
        assert_eq!(claim.headers()["Authorization"], "Bearer runner-token");
        assert!(!claim.headers().contains_key("X-Job-Token"));

        let job = Job {
            id: 5,
            token: "claimed-job-token".to_owned(),
            ..Job::default()
        };
        for (method, suffix) in [
            (Method::GET, "/source"),
            (Method::POST, "/log"),
            (Method::POST, "/status"),
        ] {
            let request = client.job_request(method.clone(), &job, suffix).build()?;
            assert_eq!(request.method(), &method);
            assert_eq!(
                request.url().path(),
                format!("/forge/api/runners/jobs/5{suffix}")
            );
            assert_eq!(request.url().query(), None);
            assert_eq!(request.headers()["Authorization"], "Bearer runner-token");
            assert_eq!(request.headers()["X-Job-Token"], "claimed-job-token");
        }
        Ok(())
    }
}
