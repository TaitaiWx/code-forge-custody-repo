mod read;
mod write;

use axum::{body::to_bytes, http::HeaderValue, response::Response};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};

use crate::http::repository::RepositoryState;

use super::{Call, RpcError};

const TEXT_LIMIT: usize = 64 * 1024;
const TRUNCATED: &str = "\n\n[... truncated, use a smaller chunk ...]";

#[derive(Deserialize)]
struct Repository {
    owner: String,
    name: String,
}

struct Tool {
    name: &'static str,
    description: &'static str,
    required: &'static [&'static str],
    optional: &'static [&'static str],
}

const TOOLS: &[Tool] = &[
    Tool {
        name: "list_repos",
        description: "List repositories visible to the caller.",
        required: &[],
        optional: &[],
    },
    Tool {
        name: "list_files",
        description: "List files at a path in a repository.",
        required: &["owner", "name"],
        optional: &["ref", "path"],
    },
    Tool {
        name: "read_file",
        description: "Read a file from a repository.",
        required: &["owner", "name", "path"],
        optional: &["ref"],
    },
    Tool {
        name: "search_code",
        description: "Search indexed default-branch files.",
        required: &["query"],
        optional: &[],
    },
    Tool {
        name: "list_prs",
        description: "List pull requests for a repository.",
        required: &["owner", "name"],
        optional: &["state"],
    },
    Tool {
        name: "list_issues",
        description: "List issues for a repository.",
        required: &["owner", "name"],
        optional: &["state"],
    },
    Tool {
        name: "create_issue",
        description: "Open a new issue.",
        required: &["owner", "name", "title"],
        optional: &["description"],
    },
    Tool {
        name: "comment_issue",
        description: "Comment on an issue.",
        required: &["owner", "name", "number", "body"],
        optional: &[],
    },
    Tool {
        name: "open_pr",
        description: "Open a pull request between branches.",
        required: &["owner", "name", "title", "source_branch", "target_branch"],
        optional: &["description"],
    },
    Tool {
        name: "comment_pr",
        description: "Comment on a pull request.",
        required: &["owner", "name", "number", "body"],
        optional: &[],
    },
];

pub(super) fn descriptions() -> Vec<Value> {
    TOOLS.iter().map(|tool| {
        let properties: Map<String, Value> = tool.required.iter().chain(tool.optional).map(|&name| {
            let schema = match (tool.name, name) {
                (_, "number") => json!({"type": "integer"}),
                ("list_prs", "state") => json!({"type": "string", "enum": ["open", "closed", "merged", "all"]}),
                ("list_issues", "state") => json!({"type": "string", "enum": ["open", "closed", "all"]}),
                _ => json!({"type": "string"}),
            };
            (name.to_owned(), schema)
        }).collect();
        json!({
            "name": tool.name,
            "description": tool.description,
            "inputSchema": {"type": "object", "properties": properties, "required": tool.required},
        })
    }).collect()
}

pub(super) async fn call(
    state: &RepositoryState,
    actor: i64,
    authorization: HeaderValue,
    request: Call,
) -> Result<String, RpcError> {
    let name = request.name.as_str();
    let args = request.arguments;
    match name {
        "create_issue" | "comment_issue" | "open_pr" | "comment_pr" => {
            write::execute(state, authorization, name, args).await
        }
        _ => read::execute(state, actor, name, args).await,
    }
}

fn decode<T: DeserializeOwned>(args: Value) -> Result<T, RpcError> {
    serde_json::from_value(args).map_err(|_| RpcError::InvalidParams)
}

fn failed(message: &str) -> RpcError {
    RpcError::ToolFailed(message.to_owned())
}

fn unavailable(error: anyhow::Error) -> RpcError {
    eprintln!("MCP repository operation unavailable: {error:#}");
    failed("repository operation unavailable")
}

async fn response_error(response: Response) -> RpcError {
    let status = response.status();
    let message = to_bytes(response.into_body(), 4096)
        .await
        .ok()
        .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
        .and_then(|body| body.get("error")?.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("repository request returned {status}"));
    RpcError::ToolFailed(message)
}

fn lines(items: impl Iterator<Item = String>, empty: &str) -> String {
    let mut output = String::new();
    for line in items {
        if output.len() + line.len() > TEXT_LIMIT {
            let mut end = TEXT_LIMIT - output.len();
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            output.push_str(&line[..end]);
            output.push_str(TRUNCATED);
            break;
        }
        output.push_str(&line);
    }
    if output.is_empty() {
        empty.to_owned()
    } else {
        output
    }
}
