use std::{collections::HashSet, time::Duration};

use axum::{
    Json,
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_store::ImportAdmission;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::sync::Semaphore;
use url::Url;

use super::{
    BODY_LIMIT, RepositoryState, api_error, checked_token, private_response, read_json, valid_name,
    worker::{self, ImportContext, Source},
};

const PER_PAGE: usize = 100;
const MAX_PAGES: usize = 100;
const MAX_PAGE_BYTES: usize = 4 * 1024 * 1024;
static LIST_SLOTS: Semaphore = Semaphore::const_new(4);

#[derive(Default, Deserialize)]
#[serde(default)]
struct RequestBody {
    org: String,
    token: Option<String>,
    target_namespace: String,
    include_private: bool,
    include_forks: bool,
    include_archived: bool,
    name_prefix: String,
    dry_run: bool,
}

#[derive(Deserialize)]
struct Repository {
    name: String,
    full_name: String,
    private: bool,
    fork: bool,
    archived: bool,
    visibility: Option<String>,
}

#[derive(Deserialize)]
struct GithubUser {
    login: String,
}

#[derive(Serialize)]
struct Item {
    name: String,
    source_url: String,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    import_id: Option<i64>,
}

#[derive(Serialize)]
struct Summary {
    discovered: usize,
    queued: usize,
    items: Vec<Item>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<&'static str>,
}

pub(super) async fn start(
    State(state): State<RepositoryState>,
    request: Request,
) -> Result<Response, Response> {
    let (context, request) = ImportContext::authorize(&state, request).await?;
    let mut input: RequestBody = read_json(request, BODY_LIMIT).await?;
    let org = input.org.trim();
    if !valid_account(org) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "org must be a GitHub organization or username",
        ));
    }
    let token = checked_token(input.token.take(), true)?;
    let preview = context
        .preview(&state.store, input.target_namespace.trim())
        .await?;
    let repositories = {
        let _permit = LIST_SLOTS.try_acquire().map_err(|_| {
            api_error(
                StatusCode::TOO_MANY_REQUESTS,
                "GitHub import discovery is busy",
            )
        })?;
        tokio::time::timeout(
            Duration::from_secs(55),
            list_repositories(
                org,
                token.as_deref().map(String::as_str),
                input.include_private,
            ),
        )
        .await
        .map_err(|_| {
            api_error(
                StatusCode::GATEWAY_TIMEOUT,
                "GitHub repository discovery timed out",
            )
        })?
        .map_err(GithubError::response)?
    };

    let mut items = Vec::with_capacity(repositories.len());
    let mut candidates = Vec::new();
    let mut selected = HashSet::new();
    for repo in repositories {
        let source = repo.clone_source();
        let name_key = repo.name.to_ascii_lowercase();
        let reason = repo.skip_reason(&input);
        let (status, reason) = if let Some(reason) = reason {
            ("skipped", Some(reason))
        } else if source.is_none() || !valid_name(&repo.name) {
            ("skipped", Some("invalid repository name"))
        } else if preview.existing.contains(&name_key) {
            ("exists", None)
        } else if preview.in_progress.contains(&name_key) || !selected.insert(name_key) {
            ("skipped", Some("already-in-progress"))
        } else {
            ("queued", None)
        };
        if status == "queued"
            && let Some(url) = &source
        {
            candidates.push((
                items.len(),
                Source {
                    name: repo.name.clone(),
                    url: url.clone(),
                },
            ));
        }
        items.push(Item {
            name: repo.name,
            source_url: source.map_or_else(String::new, String::from),
            status,
            reason,
            import_id: None,
        });
    }

    let (status, note) = if input.dry_run {
        (StatusCode::OK, None)
    } else {
        let (positions, sources): (Vec<_>, Vec<_>) = candidates.into_iter().unzip();
        let admissions =
            worker::enqueue(state, context, preview.destination, sources, token).await?;
        for (position, admission) in positions.into_iter().zip(admissions) {
            let item = &mut items[position];
            match admission {
                ImportAdmission::Accepted(id) => item.import_id = Some(id),
                ImportAdmission::Exists => item.status = "exists",
                ImportAdmission::InProgress => {
                    item.status = "skipped";
                    item.reason = Some("already-in-progress");
                }
            }
        }
        (
            StatusCode::ACCEPTED,
            Some("Imports run in the background. Poll /api/import/{id} for progress."),
        )
    };
    let summary = Summary {
        discovered: items.len(),
        queued: items.iter().filter(|item| item.status == "queued").count(),
        items,
        note,
    };
    Ok(private_response((status, Json(summary)).into_response()))
}

impl Repository {
    fn skip_reason(&self, input: &RequestBody) -> Option<&'static str> {
        if (self.private || self.visibility.as_deref() == Some("internal"))
            && !input.include_private
        {
            Some("private")
        } else if self.fork && !input.include_forks {
            Some("fork")
        } else if self.archived && !input.include_archived {
            Some("archived")
        } else if !self.name.starts_with(&input.name_prefix) {
            Some("name-prefix-mismatch")
        } else {
            None
        }
    }

    fn clone_source(&self) -> Option<Url> {
        let (owner, name) = self.full_name.split_once('/')?;
        if !valid_account(owner) || name != self.name || !valid_source_name(name) {
            return None;
        }
        let mut url = Url::parse("https://github.com/").ok()?;
        url.path_segments_mut()
            .ok()?
            .pop_if_empty()
            .push(owner)
            .push(&format!("{name}.git"));
        Some(url)
    }
}

fn valid_account(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn valid_source_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

enum GithubError {
    Unavailable,
    RateLimit,
    Unauthorized,
    NotFound,
    TooManyRepositories,
}

impl GithubError {
    fn response(self) -> Response {
        let message = match self {
            Self::Unavailable => "GitHub repository discovery failed",
            Self::RateLimit => {
                "GitHub rate limit reached; retry later or supply an authorized token"
            }
            Self::Unauthorized => {
                "GitHub denied access; check the supplied token and repository permissions"
            }
            Self::NotFound => "GitHub organization or user not found",
            Self::TooManyRepositories => "GitHub returned more than 10,000 repositories",
        };
        api_error(StatusCode::BAD_GATEWAY, message)
    }
}

async fn list_repositories(
    account: &str,
    token: Option<&str>,
    include_private: bool,
) -> Result<Vec<Repository>, GithubError> {
    let base = Url::parse("https://api.github.com/").map_err(|_| GithubError::Unavailable)?;
    let builder = reqwest::Client::builder()
        .user_agent(concat!("forged/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20));
    let client = crate::outbound::pin_public_destination(builder, &base)
        .await
        .map_err(|_| GithubError::Unavailable)?
        .build()
        .map_err(|_| GithubError::Unavailable)?;
    let github = Github {
        client,
        base,
        token,
    };
    match github
        .pages(&["orgs", account, "repos"], &[("type", "all")])
        .await
    {
        Err(GithubError::NotFound) => {}
        value => return value,
    }
    if include_private && token.is_some() {
        let (authenticated, _): (GithubUser, _) = github.get(github.url(&["user"])?).await?;
        if authenticated.login.eq_ignore_ascii_case(account) {
            return github
                .pages(&["user", "repos"], &[("affiliation", "owner")])
                .await;
        }
    }
    github
        .pages(&["users", account, "repos"], &[("type", "owner")])
        .await
}

struct Github<'a> {
    client: reqwest::Client,
    base: Url,
    token: Option<&'a str>,
}

impl Github<'_> {
    fn url(&self, segments: &[&str]) -> Result<Url, GithubError> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|_| GithubError::Unavailable)?
            .pop_if_empty()
            .extend(segments.iter().copied());
        Ok(url)
    }

    async fn pages(
        &self,
        path: &[&str],
        filters: &[(&str, &str)],
    ) -> Result<Vec<Repository>, GithubError> {
        let mut repositories = Vec::new();
        let mut seen = HashSet::new();
        for page in 1..=MAX_PAGES {
            let mut url = self.url(path)?;
            url.query_pairs_mut()
                .append_pair("per_page", &PER_PAGE.to_string())
                .append_pair("page", &page.to_string())
                .append_pair("sort", "full_name")
                .append_pair("direction", "asc")
                .extend_pairs(filters.iter().copied());
            let (batch, next): (Vec<Repository>, _) = self.get(url).await?;
            if batch.len() > PER_PAGE {
                return Err(GithubError::Unavailable);
            }
            repositories.extend(
                batch
                    .into_iter()
                    .filter(|repo| seen.insert(repo.full_name.to_ascii_lowercase())),
            );
            if !next {
                return Ok(repositories);
            }
        }
        Err(GithubError::TooManyRepositories)
    }

    async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<(T, bool), GithubError> {
        let mut request = self
            .client
            .get(url)
            .header(header::ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(token) = self.token {
            request = request.bearer_auth(token);
        }
        let mut response = request.send().await.map_err(|_| GithubError::Unavailable)?;
        let status = response.status();
        if !status.is_success() {
            return Err(match status {
                StatusCode::TOO_MANY_REQUESTS => GithubError::RateLimit,
                StatusCode::FORBIDDEN
                    if response
                        .headers()
                        .get("x-ratelimit-remaining")
                        .is_some_and(|value| value == "0")
                        || response.headers().contains_key(header::RETRY_AFTER) =>
                {
                    GithubError::RateLimit
                }
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => GithubError::Unauthorized,
                StatusCode::NOT_FOUND => GithubError::NotFound,
                _ => GithubError::Unavailable,
            });
        }
        let next = response
            .headers()
            .get_all(header::LINK)
            .iter()
            .any(|value| {
                value
                    .to_str()
                    .is_ok_and(|value| value.contains("rel=\"next\""))
            });
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| GithubError::Unavailable)?
        {
            if chunk.len() > MAX_PAGE_BYTES.saturating_sub(body.len()) {
                return Err(GithubError::Unavailable);
            }
            body.extend_from_slice(&chunk);
        }
        let data = serde_json::from_slice(&body).map_err(|_| GithubError::Unavailable)?;
        Ok((data, next))
    }
}

pub(super) async fn history(
    State(state): State<RepositoryState>,
    axum::extract::Path((owner, name)): axum::extract::Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    use forged_store::{GithubHistory, GithubImportError, GithubRecord};
    let headers = request.headers().clone();
    let (repository, actor, credential) =
        super::write_auth::authorize_repository_read_mutation(&state, &headers, &owner, &name)
            .await?;
    if !repository.can_admin || repository.is_archived {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "active repository administrator required",
        ));
    }
    let mut data: GithubHistory = read_json(request, MAX_PAGE_BYTES).await?;
    data.source.make_ascii_lowercase();
    let invalid = || api_error(StatusCode::BAD_REQUEST, "invalid GitHub history batch");
    if !data
        .source
        .split_once('/')
        .is_some_and(|(account, repo)| valid_account(account) && valid_source_name(repo))
        || data.items.is_empty()
        || data.items.len() > PER_PAGE
    {
        return Err(invalid());
    }
    let valid_sha =
        |sha: &str| matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit());
    for item in &data.items {
        if item.author.is_empty()
            || item.author.len() > 100
            || !item
                .author
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_[]".contains(&b))
            || item.body.as_ref().is_some_and(|s| s.contains('\0'))
        {
            return Err(invalid());
        }
        let valid = match &item.record {
            GithubRecord::Issue {
                number,
                title,
                pull,
                closed_at,
                ..
            } => {
                (1..=i64::from(i32::MAX)).contains(number)
                    && !title.is_empty()
                    && title.len() <= 4096
                    && !title.contains('\0')
                    && pull.as_ref().is_none_or(|pr| {
                        valid_sha(&pr.base_sha)
                            && valid_sha(&pr.head_sha)
                            && forged_git::valid_branch_name(&pr.base)
                            && (forged_git::valid_branch_name(&pr.head)
                                || pr.head.split_once(':').is_some_and(|(owner, branch)| {
                                    valid_account(owner) && forged_git::valid_branch_name(branch)
                                }))
                            && pr
                                .merge_commit
                                .as_ref()
                                .is_none_or(|sha| closed_at.is_some() && valid_sha(sha))
                    })
            }
            GithubRecord::Comment { number, id, .. } => *number > 0 && *id > 0,
            GithubRecord::Release {
                id,
                tag,
                name,
                draft,
                ..
            } => {
                *id > 0
                    && forged_git::valid_tag_name(tag)
                    && (!draft || repository.is_private)
                    && name
                        .as_ref()
                        .is_none_or(|name| name.len() <= 4096 && !name.contains('\0'))
            }
        };
        if !valid {
            return Err(invalid());
        }
    }
    let _policy = super::super::lock_write_policy(&state, repository.id).await?;
    let inserted = state
        .store
        .import_github_history(&repository, &actor, credential, &data)
        .await
        .map_err(|error| match error {
            GithubImportError::Conflict => api_error(
                StatusCode::CONFLICT,
                "conflicting release or missing parent discussion",
            ),
            GithubImportError::Access(error) => super::super::mutation_error(error),
        })?;
    Ok(private_response(
        Json(serde_json::json!({
            "inserted": inserted, "existing": data.items.len() - inserted
        }))
        .into_response(),
    ))
}
