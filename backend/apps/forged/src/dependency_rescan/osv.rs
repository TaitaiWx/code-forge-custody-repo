use std::{collections::BTreeSet, net::IpAddr, time::Duration};

use anyhow::{Context, Result, ensure};
use forged_store::{
    DEPENDENCY_RESCAN_MAX_FINDINGS, DependencyRecheckResult, DependencyRescanFinding,
    DependencyRescanPackage,
};
use reqwest::{StatusCode, Url, header, redirect};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const BATCH_SIZE: usize = 100;
const MAX_PAGE_ROUNDS: usize = 32;
const MAX_RESPONSE_BYTES: usize = 2 << 20;

pub(super) struct Endpoint {
    url: Url,
    pub(super) source: String,
}

impl Endpoint {
    pub(super) fn configured(value: &str) -> Result<Option<Self>> {
        let value = value.trim();
        if value.is_empty() {
            return Ok(None);
        }
        let invalid = "FORGED_OSV_RESCAN_URL must use a percent-encoded HTTPS URL without query, fragment or credentials";
        let (_, address) = value.split_once("://").context(invalid)?;
        let authority = address.split('/').next().context(invalid)?;
        ensure!(
            !authority.is_empty() && !authority.contains(['@', '%']),
            "{invalid}"
        );
        ensure!(!value.contains(['?', '#', '\\']), "{invalid}");
        let uri = value
            .parse::<axum::http::Uri>()
            .map_err(|_| anyhow::anyhow!("{invalid}"))?;
        let url = Url::parse(value).map_err(|_| anyhow::anyhow!("{invalid}"))?;
        let host = uri.host().context(invalid)?;
        ensure!(
            url.scheme() == "https" || (url.scheme() == "http" && loopback(host)),
            "FORGED_OSV_RESCAN_URL must use HTTPS outside loopback"
        );
        let path = &address[authority.len()..];
        ensure!(
            path.is_empty() || (path == uri.path() && path == url.path() && valid_escapes(path)),
            "{invalid}"
        );
        // Go's net/url lowercases the scheme and preserves explicitly written
        // ports and the distinction between an empty path and a trailing slash.
        let canonical = format!("{}://{address}", url.scheme());
        let source = hex::encode(Sha256::digest(canonical));
        Ok(Some(Self { url, source }))
    }
}

pub(crate) struct Client {
    endpoint: Endpoint,
    http: reqwest::Client,
}

impl Client {
    pub(crate) fn configured(value: &str) -> Result<Option<Self>> {
        let Some(endpoint) = Endpoint::configured(value)? else {
            return Ok(None);
        };
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .redirect(redirect::Policy::none())
            .build()
            .context("initialize OSV HTTP client")?;
        Ok(Some(Self { endpoint, http }))
    }

    pub(crate) fn source(&self) -> &str {
        &self.endpoint.source
    }

    pub(super) async fn recheck(
        &self,
        inventory: &[DependencyRescanPackage],
    ) -> Result<DependencyRecheckResult> {
        ensure!(!inventory.is_empty(), "empty dependency inventory");
        let mut report = DependencyRecheckResult {
            finding_count: 0,
            findings: Vec::new(),
        };
        for batch in inventory.chunks(BATCH_SIZE) {
            for (package, ids) in batch.iter().zip(self.check_batch(batch).await?) {
                report.finding_count += i64::try_from(ids.len())?;
                let remaining = DEPENDENCY_RESCAN_MAX_FINDINGS - report.findings.len();
                report
                    .findings
                    .extend(
                        ids.into_iter()
                            .take(remaining)
                            .map(|id| DependencyRescanFinding {
                                id,
                                ecosystem: package.ecosystem.clone(),
                                package: package.name.clone(),
                                version: package.version.clone(),
                                source: package.source.clone(),
                            }),
                    );
            }
        }
        Ok(report)
    }

    async fn check_batch(
        &self,
        batch: &[DependencyRescanPackage],
    ) -> Result<Vec<BTreeSet<String>>> {
        let mut queries = batch.iter().map(Query::new).collect::<Result<Vec<_>>>()?;
        let mut pending: Vec<_> = (0..batch.len()).collect();
        let mut findings = vec![BTreeSet::new(); batch.len()];
        for _ in 0..MAX_PAGE_ROUNDS {
            let pages = {
                let request = Request {
                    queries: pending.iter().map(|&pos| &queries[pos]).collect(),
                };
                self.query(&request).await?
            };
            ensure!(pages.len() == pending.len(), "wrong number of OSV results");
            let mut next = Vec::new();
            for (pos, page) in pending.into_iter().zip(pages) {
                for advisory in page.vulns.into_iter().flatten() {
                    ensure!(valid_id(&advisory.id), "invalid OSV advisory ID");
                    findings[pos].insert(advisory.id);
                }
                if let Some(token) = page.next_page_token.filter(|token| !token.is_empty()) {
                    ensure!(
                        valid_text(&token, 4096)
                            && queries[pos].page_token.as_deref() != Some(token.as_str()),
                        "invalid OSV pagination token"
                    );
                    queries[pos].page_token = Some(token);
                    next.push(pos);
                }
            }
            if next.is_empty() {
                return Ok(findings);
            }
            pending = next;
        }
        anyhow::bail!("too many OSV result pages")
    }

    async fn query(&self, request: &Request<'_>) -> Result<Vec<Page>> {
        let mut response = self
            .http
            .post(self.endpoint.url.clone())
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json")
            .body(serde_json::to_vec(request)?)
            .send()
            .await
            .context("OSV query request failed")?;
        ensure!(response.status() == StatusCode::OK, "OSV query failed");
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                chunk.len() <= MAX_RESPONSE_BYTES - body.len(),
                "OSV response limit exceeded"
            );
            body.extend_from_slice(&chunk);
        }
        let response: Response =
            serde_json::from_slice(&body).context("invalid OSV query response")?;
        Ok(response.results)
    }
}

#[derive(Serialize)]
struct Request<'a> {
    queries: Vec<&'a Query<'a>>,
}

#[derive(Serialize)]
struct Query<'a> {
    #[serde(flatten)]
    identity: Identity<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    page_token: Option<String>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Identity<'a> {
    Package {
        package: Coordinate<'a>,
        version: &'a str,
    },
    Commit {
        commit: String,
    },
}

#[derive(Serialize)]
struct Coordinate<'a> {
    name: &'a str,
    ecosystem: &'a str,
}

impl<'a> Query<'a> {
    fn new(pkg: &'a DependencyRescanPackage) -> Result<Self> {
        ensure!(
            valid_text(&pkg.name, 512)
                && valid_text(&pkg.version, 240)
                && valid_text(&pkg.ecosystem, 64),
            "invalid dependency coordinates"
        );
        let identity = if pkg.commit.is_empty() {
            Identity::Package {
                package: Coordinate {
                    name: &pkg.name,
                    ecosystem: &pkg.ecosystem,
                },
                version: &pkg.version,
            }
        } else {
            ensure!(
                matches!(pkg.commit.len(), 40 | 64)
                    && pkg.commit.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "invalid dependency commit"
            );
            Identity::Commit {
                commit: pkg.commit.to_ascii_lowercase(),
            }
        };
        Ok(Self {
            identity,
            page_token: None,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    results: Vec<Page>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    vulns: Option<Vec<Advisory>>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Advisory {
    id: String,
    #[serde(rename = "modified")]
    _modified: Option<String>,
}

fn loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn valid_escapes(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.iter().enumerate().all(|(pos, &byte)| {
        byte != b'%'
            || bytes
                .get(pos + 1..pos + 3)
                .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
    })
}

fn valid_text(text: &str, max_bytes: usize) -> bool {
    !text.is_empty()
        && text.len() <= max_bytes
        && text == text.trim()
        && !text.chars().any(char::is_control)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.bytes().enumerate().all(|(pos, byte)| {
            byte.is_ascii_alphanumeric() || (pos > 0 && matches!(byte, b'-' | b'_' | b'.'))
        })
}
