use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use forged_git::ReadRepository;
use serde::Serialize;

use super::{api_error, browse, private_response, repository::RepositoryState};

const ISSUE_FILES: &[&str] = &[
    ".github/ISSUE_TEMPLATE.md",
    ".github/issue_template.md",
    "ISSUE_TEMPLATE.md",
];
const ISSUE_DIRECTORIES: &[&str] = &[".github/ISSUE_TEMPLATE", ".github/issue_template"];
const PR_FILES: &[&str] = &[
    ".github/PULL_REQUEST_TEMPLATE.md",
    ".github/pull_request_template.md",
    "PULL_REQUEST_TEMPLATE.md",
    "docs/PULL_REQUEST_TEMPLATE.md",
];
const MAX_FILE_BYTES: usize = 1 << 20;
const MAX_ISSUE_BYTES: usize = 8 << 20;
const MAX_ISSUE_TEMPLATES: usize = 100;

#[derive(Serialize)]
struct Template {
    name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    title: String,
    body: String,
    filename: String,
}

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/repos/{owner}/{name}/templates/issue", get(issue))
        .route("/api/repos/{owner}/{name}/templates/pr", get(pull_request))
}

async fn issue(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repository, git) = state.open_browse(&headers, &owner, &name).await?;
    let templates = match git
        .resolve_commit(&repository.default_branch)
        .await
        .map_err(unavailable)?
    {
        Some(commit) => issue_templates(&git, &commit).await.map_err(unavailable)?,
        None => Vec::new(),
    };
    Ok(private_response(Json(templates).into_response()))
}

async fn pull_request(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repository, git) = state.open_browse(&headers, &owner, &name).await?;
    let mut template = None;
    if let Some(commit) = git
        .resolve_commit(&repository.default_branch)
        .await
        .map_err(unavailable)?
    {
        for path in PR_FILES {
            if let Some(found) = default_template(&git, &commit, path)
                .await
                .map_err(unavailable)?
            {
                template = Some(found);
                break;
            }
        }
    }
    Ok(private_response(Json(template).into_response()))
}

async fn issue_templates(git: &ReadRepository, commit: &str) -> Result<Vec<Template>> {
    let mut templates = Vec::new();
    let mut remaining = MAX_ISSUE_BYTES;
    for path in ISSUE_FILES {
        if let Some(template) = default_template(git, commit, path).await?
            && template.body.len() <= remaining
        {
            remaining -= template.body.len();
            templates.push(template);
        }
    }
    for directory in ISSUE_DIRECTORIES {
        let Some(entries) = browse::list_tree(git, commit, directory).await? else {
            continue;
        };
        for entry in entries {
            if templates.len() >= MAX_ISSUE_TEMPLATES || remaining == 0 {
                return Ok(templates);
            }
            let lower = entry.name.to_ascii_lowercase();
            if entry.kind != "blob"
                || !(lower.ends_with(".md") || lower.ends_with(".markdown"))
                || !usize::try_from(entry.size)
                    .is_ok_and(|size| size <= remaining.min(MAX_FILE_BYTES))
            {
                continue;
            }
            let body = text_blob(git, &entry.hash).await?;
            if body.len() > remaining {
                continue;
            }
            let (name, title) = frontmatter(&body);
            let default_name = entry.name.strip_suffix(".md").unwrap_or(&entry.name);
            remaining -= body.len();
            templates.push(Template {
                name: if name.is_empty() {
                    default_name.to_owned()
                } else {
                    name
                },
                title,
                body,
                filename: format!("{directory}/{}", entry.name),
            });
        }
    }
    Ok(templates)
}

async fn default_template(
    git: &ReadRepository,
    commit: &str,
    path: &str,
) -> Result<Option<Template>> {
    let object = format!("{commit}:{path}");
    if !browse::object_has_type(git, &object, b"blob\n").await? {
        return Ok(None);
    }
    let (status, output) = git.read_output(&["cat-file", "-s", &object]).await?;
    ensure!(status.success(), "Git could not read template size");
    let size: usize = std::str::from_utf8(&output)?.trim_end().parse()?;
    if size > MAX_FILE_BYTES {
        return Ok(None);
    }
    Ok(Some(Template {
        name: "default".to_owned(),
        title: String::new(),
        body: text_blob(git, &object).await?,
        filename: path.to_owned(),
    }))
}

async fn text_blob(git: &ReadRepository, object: &str) -> Result<String> {
    let (status, contents) = git.read_output(&["cat-file", "blob", object]).await?;
    ensure!(status.success(), "Git could not read template");
    Ok(String::from_utf8_lossy(&contents).into_owned())
}

fn frontmatter(body: &str) -> (String, String) {
    let Some((header, _)) = body
        .strip_prefix("---")
        .and_then(|rest| rest.split_once("\n---"))
    else {
        return (String::new(), String::new());
    };
    let mut name = String::new();
    let mut title = String::new();
    for (key, value) in header.lines().filter_map(|line| line.split_once(':')) {
        let value = value.trim().trim_matches(['\'', '"']);
        match key.trim().to_ascii_lowercase().as_str() {
            "name" => name = value.to_owned(),
            "title" => title = value.to_owned(),
            _ => {}
        }
    }
    (name, title)
}

fn unavailable(error: anyhow::Error) -> Response {
    eprintln!("repository templates unavailable: {error:#}");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "repository templates unavailable",
    )
}
