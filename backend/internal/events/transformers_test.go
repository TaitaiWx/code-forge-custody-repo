package events

import (
	"encoding/json"
	"strings"
	"testing"
)

// canonicalSamplePayload mirrors what Emit() actually produces: a wrapping
// envelope with `event`, `timestamp`, and `data`.
func sample(event string, data map[string]any) []byte {
	body := map[string]any{
		"event":     event,
		"timestamp": "2026-04-30T00:00:00Z",
		"data":      data,
	}
	b, _ := json.Marshal(body)
	return b
}

func TestSlackTransform_PR(t *testing.T) {
	payload := sample("pr.opened", map[string]any{
		"repo": map[string]any{"owner": "alice", "name": "tools"},
		"pr": map[string]any{
			"number": 42, "title": "fix login", "author": "bob",
			"source_branch": "feat/x", "target_branch": "main",
		},
	})
	out := applyTransformer("slack", "pr.opened", payload).Body
	var got map[string]string
	if err := json.Unmarshal(out, &got); err != nil {
		t.Fatalf("not JSON: %v: %s", err, out)
	}
	text := got["text"]
	if !strings.Contains(text, "alice/tools") {
		t.Errorf("missing repo: %q", text)
	}
	if !strings.Contains(text, "PR #42") {
		t.Errorf("missing PR number: %q", text)
	}
	if !strings.Contains(text, "fix login") {
		t.Errorf("missing title: %q", text)
	}
	if !strings.Contains(text, "bob") {
		t.Errorf("missing author: %q", text)
	}
}

func TestDingTalkTransform_Issue(t *testing.T) {
	payload := sample("issue.opened", map[string]any{
		"repo":  map[string]any{"owner": "alice", "name": "tools"},
		"issue": map[string]any{"number": 7, "title": "bug here", "author": "alice"},
	})
	out := applyTransformer("dingtalk", "issue.opened", payload).Body
	var msg struct {
		Msgtype  string `json:"msgtype"`
		Markdown struct {
			Title string `json:"title"`
			Text  string `json:"text"`
		} `json:"markdown"`
	}
	if err := json.Unmarshal(out, &msg); err != nil {
		t.Fatalf("not DingTalk JSON: %v", err)
	}
	if msg.Msgtype != "markdown" {
		t.Errorf("msgtype: %q", msg.Msgtype)
	}
	if !strings.Contains(msg.Markdown.Title, "Issue #7") {
		t.Errorf("title missing #7: %q", msg.Markdown.Title)
	}
	if !strings.Contains(msg.Markdown.Text, "**") {
		t.Errorf("body should be markdown bold: %q", msg.Markdown.Text)
	}
}

func TestFeishuTransform_Push(t *testing.T) {
	payload := sample("push", map[string]any{
		"repo":    map[string]any{"owner": "alice", "name": "tools"},
		"ref":     "refs/heads/main",
		"pusher":  "alice",
		"new_sha": "abcdef0123456789",
	})
	out := applyTransformer("feishu", "push", payload).Body
	var card map[string]any
	if err := json.Unmarshal(out, &card); err != nil {
		t.Fatalf("not Feishu JSON: %v", err)
	}
	if card["msg_type"] != "interactive" {
		t.Errorf("msg_type: %v", card["msg_type"])
	}
	cardMap, _ := card["card"].(map[string]any)
	header, _ := cardMap["header"].(map[string]any)
	title, _ := header["title"].(map[string]any)
	if !strings.Contains(title["content"].(string), "alice pushed to main") {
		t.Errorf("header title: %v", title)
	}
}

func TestRawTransform_Untouched(t *testing.T) {
	payload := sample("issue.opened", map[string]any{"x": 1})
	out := applyTransformer("raw", "issue.opened", payload).Body
	if string(out) != string(payload) {
		t.Errorf("raw should pass through untouched")
	}
	out = applyTransformer("", "issue.opened", payload).Body
	if string(out) != string(payload) {
		t.Errorf("empty should also pass through")
	}
}

func TestUnknownTransform_FallbackRaw(t *testing.T) {
	payload := sample("issue.opened", map[string]any{"x": 1})
	out := applyTransformer("teams", "issue.opened", payload).Body
	if string(out) != string(payload) {
		t.Errorf("unknown transformer should fall back to raw")
	}
}
