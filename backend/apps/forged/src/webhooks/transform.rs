use std::borrow::Cow;

use serde_json::{Value, json};

pub(super) fn body<'a>(transformer: &str, event: &str, payload: &'a str) -> Cow<'a, str> {
    let transformer = transformer.to_ascii_lowercase();
    if !matches!(
        transformer.as_str(),
        "slack" | "dingtalk" | "feishu" | "lark"
    ) {
        return Cow::Borrowed(payload);
    }
    let document = serde_json::from_str::<Value>(payload).unwrap_or(Value::Null);
    let (title, summary) = summarize(event, &document["data"]);
    let value = match transformer.as_str() {
        "slack" => {
            let text = if summary.is_empty() {
                title
            } else {
                format!("{title}\n{summary}")
            };
            json!({"text": text})
        }
        "dingtalk" => {
            let mut markdown = format!("**{title}**");
            if !summary.is_empty() {
                markdown.push_str("\n\n");
                markdown.push_str(&summary);
            }
            json!({"msgtype": "markdown", "markdown": {"title": title, "text": markdown}})
        }
        _ => json!({
            "msg_type": "interactive",
            "card": {
                "header": {"title": {"tag": "plain_text", "content": title}, "template": "blue"},
                "elements": [{"tag": "div", "text": {"tag": "lark_md", "content": summary}}]
            }
        }),
    };
    Cow::Owned(value.to_string())
}

fn summarize(event: &str, data: &Value) -> (String, String) {
    let repo = format!(
        "[{}/{}]",
        text(&data["repo"]["owner"]),
        text(&data["repo"]["name"])
    );
    let pr = &data["pr"];
    let issue = &data["issue"];
    let mut summary = String::new();
    let title = match event {
        "push" => {
            let reference = text(&data["ref"]);
            let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
            let oid: String = text(&data["new_sha"]).chars().take(7).collect();
            summary = format!("commit `{oid}`");
            format!("{repo} {} pushed to {branch}", text(&data["pusher"]))
        }
        "pr.opened" => {
            summary = format!(
                "by *{}* ({} → {})",
                text(&pr["author"]),
                text(&pr["source_branch"]),
                text(&pr["target_branch"])
            );
            format!("{repo} PR #{} opened: {}", number(pr), text(&pr["title"]))
        }
        "pr.merged" => {
            summary = format!("merged into `{}`", text(&pr["target_branch"]));
            format!("{repo} PR #{} merged: {}", number(pr), text(&pr["title"]))
        }
        "pr.closed" => format!("{repo} PR #{} closed: {}", number(pr), text(&pr["title"])),
        "issue.opened" => {
            summary = format!("by *{}*", text(&issue["author"]));
            format!(
                "{repo} Issue #{} opened: {}",
                number(issue),
                text(&issue["title"])
            )
        }
        "issue.closed" => format!(
            "{repo} Issue #{} closed: {}",
            number(issue),
            text(&issue["title"])
        ),
        "release.created" => format!("{repo} Release {} published", text(&data["tag"])),
        "pipeline.completed" => format!(
            "{repo} Pipeline {}: {}",
            text(&data["status"]),
            text(&data["ref"])
        ),
        _ => format!("{repo} {event}"),
    };
    (title, summary)
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn number(value: &Value) -> Cow<'_, str> {
    match value.get("number") {
        Some(Value::String(number)) => Cow::Borrowed(number),
        Some(Value::Number(number)) => Cow::Owned(number.to_string()),
        _ if value.is_object() => Cow::Borrowed("<nil>"),
        _ => Cow::Borrowed(""),
    }
}
