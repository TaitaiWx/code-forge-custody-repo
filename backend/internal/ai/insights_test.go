package ai

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
)

// capturingChat is an OpenAI-compatible fake that records the last request
// so tests can assert on the prompt the provider built.
type capturingChat struct {
	srv     *httptest.Server
	mu      sync.Mutex
	lastReq chatRequest
	content string
}

func newCapturingChat(t *testing.T, content string) *capturingChat {
	t.Helper()
	c := &capturingChat{content: content}
	c.srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		raw, _ := io.ReadAll(r.Body)
		var req chatRequest
		_ = json.Unmarshal(raw, &req)
		c.mu.Lock()
		c.lastReq = req
		c.mu.Unlock()
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{
			"choices": []any{map[string]any{"message": map[string]any{"role": "assistant", "content": c.content}}},
		})
	}))
	t.Cleanup(c.srv.Close)
	return c
}

func (c *capturingChat) last() chatRequest {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.lastReq
}

func TestLanguageDirective(t *testing.T) {
	if !strings.Contains(languageDirective("zh"), "Chinese") {
		t.Error("zh directive")
	}
	if !strings.Contains(languageDirective("EN"), "English") {
		t.Error("en directive")
	}
	if !strings.Contains(languageDirective(""), "same language") {
		t.Error("default directive")
	}
}

func TestNudgeStalePR_Disabled(t *testing.T) {
	_, err := New(Config{}).NudgeStalePR(context.Background(), StalePRInput{})
	if !errors.Is(err, ErrDisabled) {
		t.Errorf("want ErrDisabled, got %v", err)
	}
}

func TestNudgeStalePR_HappyPath(t *testing.T) {
	m := newCapturingChat(t, "```json\n{\"headline\":\"PR #7 idle 9 days\",\"review_comment\":\"- rebase\",\"nudge_message\":\"@bob could you take a look?\",\"next_action\":\"ping bob\"}\n```")
	p := New(Config{APIKey: "k", BaseURL: m.srv.URL})
	files := make([]string, 35)
	for i := range files {
		files[i] = "pkg/f" + string(rune('a'+i%26)) + ".go"
	}
	out, err := p.NudgeStalePR(context.Background(), StalePRInput{
		Repo: "alice/r", Number: 7, Title: "Add cache", Author: "alice",
		SourceBranch: "feat", TargetBranch: "main", IsDraft: true,
		DaysOpen: 12, DaysIdle: 9,
		Reviewers:     []PRReviewerState{{Username: "bob", State: "pending"}},
		FilesChanged:  files,
		PipelineState: "failure",
		LastActivity:  "comment by bob",
		Description:   strings.Repeat("d", 2000),
		Lang:          "zh",
	})
	if err != nil {
		t.Fatalf("nudge: %v", err)
	}
	if out.Headline != "PR #7 idle 9 days" || out.NudgeMessage == "" || out.ReviewComment == "" {
		t.Errorf("parsed: %+v", out)
	}
	if out.BlockedOn != "unknown" {
		t.Errorf("blocked_on default: %q", out.BlockedOn)
	}
	req := m.last()
	if len(req.Messages) != 2 {
		t.Fatalf("messages: %+v", req.Messages)
	}
	if !strings.Contains(req.Messages[0].Content, "Simplified Chinese") {
		t.Error("system prompt missing language directive")
	}
	user := req.Messages[1].Content
	for _, want := range []string{"PR #7: Add cache", "@bob: pending", "Days since last activity: 9", "Draft: yes", "failure", "and 5 more", "(truncated)"} {
		if !strings.Contains(user, want) {
			t.Errorf("user prompt missing %q", want)
		}
	}
}

func TestNudgeStalePR_NoReviewersAndBadJSON(t *testing.T) {
	m := newCapturingChat(t, "not json")
	p := New(Config{APIKey: "k", BaseURL: m.srv.URL})
	if _, err := p.NudgeStalePR(context.Background(), StalePRInput{Number: 1}); err == nil {
		t.Error("expected parse error")
	}
	if !strings.Contains(m.last().Messages[1].Content, "Requested reviewers: (none)") {
		t.Error("no-reviewer line missing")
	}
}

func TestRankRiskFiles_Disabled(t *testing.T) {
	_, err := New(Config{}).RankRiskFiles(context.Background(), "a/b", 90, nil, "")
	if !errors.Is(err, ErrDisabled) {
		t.Errorf("want ErrDisabled, got %v", err)
	}
}

func TestRankRiskFiles_EmptyShortCircuits(t *testing.T) {
	m := newCapturingChat(t, "unused")
	p := New(Config{APIKey: "k", BaseURL: m.srv.URL})
	out, err := p.RankRiskFiles(context.Background(), "a/b", 90, nil, "")
	if err != nil || out == nil || len(out.Picks) != 0 {
		t.Fatalf("empty: %v %+v", err, out)
	}
	if len(m.last().Messages) != 0 {
		t.Error("model should not be called for empty input")
	}
}

func TestRankRiskFiles_FiltersUnknownPaths(t *testing.T) {
	m := newCapturingChat(t, `{"headline":"two hot spots","picks":[{"path":"a.go","why_risky":"r","refactor_suggestion":"s"},{"path":"invented.go","why_risky":"x","refactor_suggestion":"y"}]}`)
	p := New(Config{APIKey: "k", BaseURL: m.srv.URL})
	out, err := p.RankRiskFiles(context.Background(), "alice/r", 30, []RiskFileInput{
		{Path: "a.go", Commits: 9, Authors: 3, HasTestPair: false, LastModified: "2026-01-01"},
		{Path: "b.go", Commits: 2, Authors: 1, HasTestPair: true},
	}, "")
	if err != nil {
		t.Fatalf("rank: %v", err)
	}
	if out.Headline != "two hot spots" || len(out.Picks) != 1 || out.Picks[0].Path != "a.go" {
		t.Errorf("picks: %+v", out)
	}
	req := m.last()
	if !strings.Contains(req.Messages[0].Content, "English") {
		t.Error("default directive should be English")
	}
	if !strings.Contains(req.Messages[1].Content, "a.go (commits=9, authors=3, has_test_pair=false") {
		t.Errorf("user prompt: %s", req.Messages[1].Content)
	}
}

func TestRankRiskFiles_BadJSON(t *testing.T) {
	m := newCapturingChat(t, "{")
	p := New(Config{APIKey: "k", BaseURL: m.srv.URL})
	if _, err := p.RankRiskFiles(context.Background(), "a/b", 30, []RiskFileInput{{Path: "x"}}, "zh"); err == nil {
		t.Error("expected parse error")
	}
}
