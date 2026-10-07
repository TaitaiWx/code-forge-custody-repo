package events

import (
	"encoding/json"
	"fmt"
	"strings"
)

// Transformer converts the canonical forged event payload into the format the
// destination expects. Returns the new body to POST + any extra headers to
// merge into the request.
type transformResult struct {
	Body    []byte
	Headers map[string]string
}

// applyTransformer dispatches by name. Returns the original payload unchanged
// for "raw" or unknown transformers, so it's safe to call without checking.
func applyTransformer(name, event string, payload []byte) transformResult {
	switch strings.ToLower(name) {
	case "slack":
		return slackTransform(event, payload)
	case "dingtalk":
		return dingtalkTransform(event, payload)
	case "feishu", "lark":
		return feishuTransform(event, payload)
	}
	return transformResult{Body: payload}
}

// canonical event shape: { "event": "...", "timestamp": "...", "data": {...} }
type canonicalEvent struct {
	Event     string                 `json:"event"`
	Timestamp string                 `json:"timestamp"`
	Data      map[string]interface{} `json:"data"`
}

// summarize turns a canonical event into a short human-readable line.
// Returns (title, body, url). All best-effort — missing fields render empty.
func summarize(event string, payload []byte) (title, body, url string) {
	var c canonicalEvent
	_ = json.Unmarshal(payload, &c)
	d := c.Data
	if d == nil {
		d = map[string]interface{}{}
	}
	repo := mapStr(d, "repo", "owner") + "/" + mapStr(d, "repo", "name")
	switch event {
	case "push":
		ref := strings.TrimPrefix(stringField(d, "ref"), "refs/heads/")
		pusher := stringField(d, "pusher")
		title = fmt.Sprintf("[%s] %s pushed to %s", repo, pusher, ref)
		body = fmt.Sprintf("commit `%s`", shortSHA(stringField(d, "new_sha")))
	case "pr.opened":
		pr := submap(d, "pr")
		title = fmt.Sprintf("[%s] PR #%v opened: %s", repo, anyField(pr, "number"), stringField(pr, "title"))
		body = fmt.Sprintf("by *%s* (%s → %s)", stringField(pr, "author"), stringField(pr, "source_branch"), stringField(pr, "target_branch"))
	case "pr.merged":
		pr := submap(d, "pr")
		title = fmt.Sprintf("[%s] PR #%v merged: %s", repo, anyField(pr, "number"), stringField(pr, "title"))
		body = fmt.Sprintf("merged into `%s`", stringField(pr, "target_branch"))
	case "pr.closed":
		pr := submap(d, "pr")
		title = fmt.Sprintf("[%s] PR #%v closed: %s", repo, anyField(pr, "number"), stringField(pr, "title"))
	case "issue.opened":
		issue := submap(d, "issue")
		title = fmt.Sprintf("[%s] Issue #%v opened: %s", repo, anyField(issue, "number"), stringField(issue, "title"))
		body = fmt.Sprintf("by *%s*", stringField(issue, "author"))
	case "issue.closed":
		issue := submap(d, "issue")
		title = fmt.Sprintf("[%s] Issue #%v closed: %s", repo, anyField(issue, "number"), stringField(issue, "title"))
	case "release.created":
		title = fmt.Sprintf("[%s] Release %s published", repo, stringField(d, "tag"))
	case "pipeline.completed":
		status := stringField(d, "status")
		title = fmt.Sprintf("[%s] Pipeline %s: %s", repo, status, stringField(d, "ref"))
	default:
		title = fmt.Sprintf("[%s] %s", repo, event)
	}
	return title, body, url
}

// ---- Slack ----
// https://api.slack.com/messaging/webhooks  → Incoming Webhook URL accepts {text, blocks}
func slackTransform(event string, payload []byte) transformResult {
	title, body, _ := summarize(event, payload)
	text := title
	if body != "" {
		text += "\n" + body
	}
	out, _ := json.Marshal(map[string]string{"text": text})
	return transformResult{Body: out}
}

// ---- DingTalk (钉钉) ----
// https://open.dingtalk.com/document/group/custom-robot-access — markdown msgtype
func dingtalkTransform(event string, payload []byte) transformResult {
	title, body, _ := summarize(event, payload)
	md := "**" + title + "**"
	if body != "" {
		md += "\n\n" + body
	}
	out, _ := json.Marshal(map[string]any{
		"msgtype": "markdown",
		"markdown": map[string]string{
			"title": title,
			"text":  md,
		},
	})
	return transformResult{Body: out}
}

// ---- Feishu / Lark (飞书) ----
// https://open.feishu.cn/document/client-docs/bot-v1/add-custom-bot — interactive card
func feishuTransform(event string, payload []byte) transformResult {
	title, body, _ := summarize(event, payload)
	card := map[string]any{
		"msg_type": "interactive",
		"card": map[string]any{
			"header": map[string]any{
				"title":    map[string]string{"tag": "plain_text", "content": title},
				"template": "blue",
			},
			"elements": []any{
				map[string]any{
					"tag":  "div",
					"text": map[string]string{"tag": "lark_md", "content": body},
				},
			},
		},
	}
	out, _ := json.Marshal(card)
	return transformResult{Body: out}
}

// --- helpers ---

func stringField(m map[string]interface{}, key string) string {
	if m == nil {
		return ""
	}
	if v, ok := m[key].(string); ok {
		return v
	}
	return ""
}

func anyField(m map[string]interface{}, key string) interface{} {
	if m == nil {
		return ""
	}
	return m[key]
}

func submap(m map[string]interface{}, key string) map[string]interface{} {
	if m == nil {
		return nil
	}
	if v, ok := m[key].(map[string]interface{}); ok {
		return v
	}
	return nil
}

// mapStr walks nested maps and returns a string at the final key.
func mapStr(m map[string]interface{}, keys ...string) string {
	cur := m
	for i, k := range keys {
		if cur == nil {
			return ""
		}
		if i == len(keys)-1 {
			if v, ok := cur[k].(string); ok {
				return v
			}
			return ""
		}
		next, _ := cur[k].(map[string]interface{})
		cur = next
	}
	return ""
}

func shortSHA(s string) string {
	if len(s) > 7 {
		return s[:7]
	}
	return s
}
