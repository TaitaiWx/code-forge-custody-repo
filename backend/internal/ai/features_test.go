package ai

import (
	"context"
	"strings"
	"testing"
)

// Round 23 batch 3: feature-method tests on top of the existing
// mock-OpenAI infrastructure from ai_test.go. The previous round
// drove Chat/ChatStream/Embed direct; this round covers the wrapper
// methods (ReviewPR, SuggestCommitMessage*, DiagnosePipeline*,
// ExplainCode*) plus the pure helpers (truncate, stripJSONFences).

// ---------------- stripJSONFences ----------------

func TestStripJSONFences_NoFences(t *testing.T) {
	got := stripJSONFences(`{"comments": []}`)
	if got != `{"comments": []}` {
		t.Errorf("no-fence stripped to %q", got)
	}
}

func TestStripJSONFences_BacktickJSONBlock(t *testing.T) {
	in := "```json\n{\"comments\": []}\n```"
	got := stripJSONFences(in)
	if got != `{"comments": []}` {
		t.Errorf("backtick-json: got %q", got)
	}
}

func TestStripJSONFences_PlainBackticks(t *testing.T) {
	in := "```\n{\"x\": 1}\n```"
	got := stripJSONFences(in)
	if got != `{"x": 1}` {
		t.Errorf("plain-backticks: got %q", got)
	}
}

func TestStripJSONFences_TrimsWhitespace(t *testing.T) {
	got := stripJSONFences("   \n {\"a\":1}  \n")
	if got != `{"a":1}` {
		t.Errorf("trim whitespace: got %q", got)
	}
}

// ---------------- truncate (private helper, used in error messages) ----------------

func TestTruncate_Short(t *testing.T) {
	got := truncate("hello", 100)
	if got != "hello" {
		t.Errorf("short: %q", got)
	}
}

func TestTruncate_Long(t *testing.T) {
	got := truncate("hello world", 5)
	if got != "hello…" {
		t.Errorf("long: %q", got)
	}
}

// ---------------- ReviewPR ----------------

func TestReviewPR_DisabledReturnsError(t *testing.T) {
	p := New(Config{})
	_, err := p.ReviewPR(context.Background(), "title", "desc", "diff")
	if err == nil {
		t.Error("disabled: no error")
	}
}

// Happy path: mock returns a JSON doc with comments array; ReviewPR
// parses it and fills in default severity.
func TestReviewPR_HappyPath_ParsesComments(t *testing.T) {
	m := newMockOpenAI()
	m.chatBody = `{"choices":[{"message":{"role":"assistant","content":"{\"comments\":[{\"file\":\"a.go\",\"line\":10,\"severity\":\"warning\",\"body\":\"nil check missing\"},{\"file\":\"b.go\",\"line\":1,\"body\":\"defaults to info\"}]}"}}]}`
	defer m.Close()
	p := New(Config{APIKey: "k", BaseURL: m.URL()})
	cs, err := p.ReviewPR(context.Background(), "title", "desc", "diff bytes")
	if err != nil {
		t.Fatalf("review: %v", err)
	}
	if len(cs) != 2 {
		t.Fatalf("expected 2 comments, got %d: %+v", len(cs), cs)
	}
	if cs[0].File != "a.go" || cs[0].Line != 10 || cs[0].Severity != "warning" {
		t.Errorf("first comment wrong: %+v", cs[0])
	}
	// Second comment was missing severity → defaulted to "info".
	if cs[1].Severity != "info" {
		t.Errorf("default severity not info: %q", cs[1].Severity)
	}
}

// Mock returns junk content → parse fails, error mentions "parse".
func TestReviewPR_BadJSONResponse_ReturnsError(t *testing.T) {
	m := newMockOpenAI()
	m.chatBody = `{"choices":[{"message":{"role":"assistant","content":"not json at all"}}]}`
	defer m.Close()
	p := New(Config{APIKey: "k", BaseURL: m.URL()})
	_, err := p.ReviewPR(context.Background(), "t", "d", "diff")
	if err == nil {
		t.Fatal("bad JSON: no error")
	}
	if !strings.Contains(err.Error(), "parse") {
		t.Errorf("error missing 'parse': %v", err)
	}
}

// Huge diff → truncated to ~30k chars before being sent. We can't see
// the request body easily, but we can confirm the call still returns
// successfully (no panic on slicing) when input >30k.
func TestReviewPR_HugeDiffTruncated_NoPanic(t *testing.T) {
	m := newMockOpenAI()
	m.chatBody = `{"choices":[{"message":{"role":"assistant","content":"{\"comments\":[]}"}}]}`
	defer m.Close()
	p := New(Config{APIKey: "k", BaseURL: m.URL()})
	bigDiff := strings.Repeat("a", 40000)
	_, err := p.ReviewPR(context.Background(), "t", "d", bigDiff)
	if err != nil {
		t.Errorf("huge diff: %v", err)
	}
}

// Mock returns fenced JSON — stripJSONFences should unwrap.
func TestReviewPR_FencedJSON_Parsed(t *testing.T) {
	m := newMockOpenAI()
	m.chatBody = `{"choices":[{"message":{"role":"assistant","content":"` + "```json\\n{\\\"comments\\\":[]}\\n```" + `"}}]}`
	defer m.Close()
	p := New(Config{APIKey: "k", BaseURL: m.URL()})
	cs, err := p.ReviewPR(context.Background(), "t", "d", "diff")
	if err != nil {
		t.Fatalf("fenced: %v", err)
	}
	if len(cs) != 0 {
		t.Errorf("expected 0 comments, got %d", len(cs))
	}
}

// ---------------- SuggestCommitMessage ----------------

func TestSuggestCommitMessage_DisabledReturnsError(t *testing.T) {
	p := New(Config{})
	_, err := p.SuggestCommitMessage(context.Background(), "diff")
	if err == nil {
		t.Error("disabled: no error")
	}
}

func TestSuggestCommitMessage_HappyPath(t *testing.T) {
	m := newMockOpenAI()
	m.chatBody = `{"choices":[{"message":{"role":"assistant","content":"feat: add user preferences\n\n- add settings page\n- wire to backend"}}]}`
	defer m.Close()
	p := New(Config{APIKey: "k", BaseURL: m.URL()})
	msg, err := p.SuggestCommitMessage(context.Background(), "+++ a/foo.go")
	if err != nil {
		t.Fatalf("suggest: %v", err)
	}
	if !strings.Contains(msg, "feat:") {
		t.Errorf("missing feat: prefix: %q", msg)
	}
}

func TestSuggestCommitMessage_LongDiffTruncated_NoPanic(t *testing.T) {
	m := newMockOpenAI()
	defer m.Close()
	p := New(Config{APIKey: "k", BaseURL: m.URL()})
	big := strings.Repeat("x", 10000) // >8000 char threshold
	_, err := p.SuggestCommitMessage(context.Background(), big)
	if err != nil {
		t.Errorf("big diff: %v", err)
	}
}

// ---------------- SuggestCommitMessageStream ----------------

func TestSuggestCommitMessageStream_DisabledReturnsError(t *testing.T) {
	p := New(Config{})
	err := p.SuggestCommitMessageStream(context.Background(), "diff", func(string) {})
	if err == nil {
		t.Error("disabled: no error")
	}
}

func TestSuggestCommitMessageStream_HappyPath(t *testing.T) {
	m := newMockOpenAI()
	m.chatStream = []string{"feat: ", "add ", "thing"}
	defer m.Close()
	p := New(Config{APIKey: "k", BaseURL: m.URL()})
	var got []string
	err := p.SuggestCommitMessageStream(context.Background(), "diff", func(c string) {
		got = append(got, c)
	})
	if err != nil {
		t.Fatalf("stream: %v", err)
	}
	if strings.Join(got, "") != "feat: add thing" {
		t.Errorf("stream content: %v", got)
	}
}

func TestSuggestCommitMessageStream_LongDiffTruncated_NoPanic(t *testing.T) {
	m := newMockOpenAI()
	defer m.Close()
	p := New(Config{APIKey: "k", BaseURL: m.URL()})
	big := strings.Repeat("x", 10000)
	err := p.SuggestCommitMessageStream(context.Background(), big, func(string) {})
	if err != nil {
		t.Errorf("big diff: %v", err)
	}
}

// ---------------- ExplainCode ----------------

func TestExplainCode_DisabledReturnsError(t *testing.T) {
	p := New(Config{})
	_, err := p.ExplainCode(context.Background(), "go", "package main")
	if err == nil {
		t.Error("disabled: no error")
	}
}

func TestExplainCode_HappyPath(t *testing.T) {
	m := newMockOpenAI()
	m.chatBody = `{"choices":[{"message":{"role":"assistant","content":"This function adds two integers and returns the sum."}}]}`
	defer m.Close()
	p := New(Config{APIKey: "k", BaseURL: m.URL()})
	out, err := p.ExplainCode(context.Background(), "go", "func add(a, b int) int { return a + b }")
	if err != nil {
		t.Fatalf("explain: %v", err)
	}
	if !strings.Contains(out, "sum") {
		t.Errorf("explanation: %q", out)
	}
}

// ---------------- ExplainCodeStream ----------------

func TestExplainCodeStream_DisabledReturnsError(t *testing.T) {
	p := New(Config{})
	err := p.ExplainCodeStream(context.Background(), "go", "code", func(string) {})
	if err == nil {
		t.Error("disabled: no error")
	}
}

func TestExplainCodeStream_HappyPath(t *testing.T) {
	m := newMockOpenAI()
	m.chatStream = []string{"This ", "is ", "a ", "function."}
	defer m.Close()
	p := New(Config{APIKey: "k", BaseURL: m.URL()})
	var sb strings.Builder
	err := p.ExplainCodeStream(context.Background(), "go", "code", func(c string) {
		sb.WriteString(c)
	})
	if err != nil {
		t.Fatalf("stream: %v", err)
	}
	if sb.String() != "This is a function." {
		t.Errorf("stream: %q", sb.String())
	}
}

// ---------------- DiagnosePipeline ----------------

func TestDiagnosePipeline_DisabledReturnsError(t *testing.T) {
	p := New(Config{})
	_, err := p.DiagnosePipeline(context.Background(), "summary", "logs")
	if err == nil {
		t.Error("disabled: no error")
	}
}

func TestDiagnosePipeline_HappyPath(t *testing.T) {
	m := newMockOpenAI()
	m.chatBody = `{"choices":[{"message":{"role":"assistant","content":"**Root cause**: missing dependency."}}]}`
	defer m.Close()
	p := New(Config{APIKey: "k", BaseURL: m.URL()})
	out, err := p.DiagnosePipeline(context.Background(), "pipeline 5", "error: cmd not found")
	if err != nil {
		t.Fatalf("diagnose: %v", err)
	}
	if !strings.Contains(out, "Root cause") {
		t.Errorf("missing root cause: %q", out)
	}
}

// Tail-keeping: 30k logs → keep last 20k. Confirms no panic on big input.
func TestDiagnosePipeline_HugeLogsTruncated_NoPanic(t *testing.T) {
	m := newMockOpenAI()
	defer m.Close()
	p := New(Config{APIKey: "k", BaseURL: m.URL()})
	bigLogs := strings.Repeat("x", 30000)
	_, err := p.DiagnosePipeline(context.Background(), "p", bigLogs)
	if err != nil {
		t.Errorf("big logs: %v", err)
	}
}

// ---------------- DiagnosePipelineStream ----------------

func TestDiagnosePipelineStream_DisabledReturnsError(t *testing.T) {
	p := New(Config{})
	err := p.DiagnosePipelineStream(context.Background(), "s", "l", func(string) {})
	if err == nil {
		t.Error("disabled: no error")
	}
}

func TestDiagnosePipelineStream_HappyPath(t *testing.T) {
	m := newMockOpenAI()
	m.chatStream = []string{"**", "Root", " cause**"}
	defer m.Close()
	p := New(Config{APIKey: "k", BaseURL: m.URL()})
	var sb strings.Builder
	err := p.DiagnosePipelineStream(context.Background(), "p", "logs", func(c string) {
		sb.WriteString(c)
	})
	if err != nil {
		t.Fatalf("stream: %v", err)
	}
	if !strings.Contains(sb.String(), "Root") {
		t.Errorf("stream: %q", sb.String())
	}
}

func TestDiagnosePipelineStream_HugeLogsTruncated_NoPanic(t *testing.T) {
	m := newMockOpenAI()
	defer m.Close()
	p := New(Config{APIKey: "k", BaseURL: m.URL()})
	bigLogs := strings.Repeat("x", 30000)
	err := p.DiagnosePipelineStream(context.Background(), "p", bigLogs, func(string) {})
	if err != nil {
		t.Errorf("big logs: %v", err)
	}
}
