package ai

import (
	"context"
	"encoding/json"
	"fmt"
	"strings"
)

// ReviewComment is a single anchored review suggestion.
type ReviewComment struct {
	File     string `json:"file"`
	Line     int    `json:"line"`
	Severity string `json:"severity"` // "info" | "suggestion" | "warning"
	Body     string `json:"body"`
}

// ReviewPR runs an LLM-driven code review on a PR diff. Returns at most ~10 high-signal comments.
// `diffText` should be the unified diff (newest-on-bottom). `prTitle` and `prDescription`
// are passed for context. Returns an empty slice if AI is disabled.
func (p *Provider) ReviewPR(ctx context.Context, prTitle, prDescription, diffText string) ([]ReviewComment, error) {
	if !p.Enabled() {
		return nil, ErrDisabled
	}
	// Truncate huge diffs so we don't blow the context window. Keep first ~30K chars.
	if len(diffText) > 30000 {
		diffText = diffText[:30000] + "\n\n... (diff truncated for review) ..."
	}
	system := `You are a senior code reviewer. Review the following pull request diff and produce at most 10 high-signal inline comments.

Output STRICT JSON only — a single object with key "comments" whose value is an array. Each item has: "file" (string, the post-image path), "line" (integer, the line number in the new file), "severity" ("info"|"suggestion"|"warning"), "body" (markdown).

Focus on:
- bugs, off-by-one, nil derefs, race conditions, unhandled errors
- security issues (injection, missing auth, secrets in code)
- API or contract changes that break callers
- missing tests for new behavior
- performance hotspots

Skip nitpicks (formatting, naming taste). If the diff looks clean, return {"comments": []}. Do not include code blocks larger than 5 lines in the body.`

	user := fmt.Sprintf("PR title: %s\n\nDescription:\n%s\n\n--- DIFF ---\n%s", prTitle, prDescription, diffText)
	resp, err := p.Chat(ctx, []Message{
		{Role: "system", Content: system},
		{Role: "user", Content: user},
	}, func(r *chatRequest) { r.Temperature = 0.1; r.MaxTokens = 3000 })
	if err != nil {
		return nil, err
	}
	resp = stripJSONFences(resp)
	var out struct {
		Comments []ReviewComment `json:"comments"`
	}
	if err := json.Unmarshal([]byte(resp), &out); err != nil {
		return nil, fmt.Errorf("parse AI review: %w (response: %s)", err, truncate(resp, 200))
	}
	for i := range out.Comments {
		if out.Comments[i].Severity == "" {
			out.Comments[i].Severity = "info"
		}
	}
	return out.Comments, nil
}

// SuggestCommitMessage takes a diff and returns a Conventional Commits-style message.
func (p *Provider) SuggestCommitMessage(ctx context.Context, diffText string) (string, error) {
	if !p.Enabled() {
		return "", ErrDisabled
	}
	if len(diffText) > 8000 {
		diffText = diffText[:8000] + "\n... (truncated)"
	}
	system := `Read this git diff and write a concise conventional commit message: a short subject (<=72 chars, imperative, lowercase first word) followed by a blank line and 1-3 bullet points explaining the why. No code blocks. Output only the message text.`
	return p.Chat(ctx, []Message{
		{Role: "system", Content: system},
		{Role: "user", Content: diffText},
	}, func(r *chatRequest) { r.MaxTokens = 400 })
}

// SuggestCommitMessageStream is the streaming variant: deltas arrive via
// onChunk so the UI can render the message as it generates.
func (p *Provider) SuggestCommitMessageStream(ctx context.Context, diffText string, onChunk func(string)) error {
	if !p.Enabled() {
		return ErrDisabled
	}
	if len(diffText) > 8000 {
		diffText = diffText[:8000] + "\n... (truncated)"
	}
	system := `Read this git diff and write a concise conventional commit message: a short subject (<=72 chars, imperative, lowercase first word) followed by a blank line and 1-3 bullet points explaining the why. No code blocks. Output only the message text.`
	return p.ChatStream(ctx, []Message{
		{Role: "system", Content: system},
		{Role: "user", Content: diffText},
	}, onChunk)
}

// DiagnosePipelineStream is the streaming variant of DiagnosePipeline.
func (p *Provider) DiagnosePipelineStream(ctx context.Context, pipelineSummary, jobLogs string, onChunk func(string)) error {
	if !p.Enabled() {
		return ErrDisabled
	}
	if len(jobLogs) > 20000 {
		jobLogs = "... (head truncated) ...\n" + jobLogs[len(jobLogs)-20000:]
	}
	system := `You are a CI/CD diagnostic assistant. Given a failed pipeline summary and the failed job's log tail, produce a SHORT Markdown analysis (<=300 words) with:
1. **Root cause** (one sentence)
2. **Evidence** (quote the specific log lines that prove it, blockquote)
3. **Suggested fix** (concrete: file path, command, or config change)
If the cause is environmental (network, missing tool), say so explicitly.`
	user := fmt.Sprintf("Pipeline:\n%s\n\nJob logs (tail):\n```\n%s\n```", pipelineSummary, jobLogs)
	return p.ChatStream(ctx, []Message{
		{Role: "system", Content: system},
		{Role: "user", Content: user},
	}, onChunk)
}

// ExplainCodeStream is the streaming variant of ExplainCode.
func (p *Provider) ExplainCodeStream(ctx context.Context, language, code string, onChunk func(string)) error {
	if !p.Enabled() {
		return ErrDisabled
	}
	system := `You are a senior engineer. Explain the following code chunk to an experienced developer who is new to this codebase. Be concise (<=200 words). Cover: what it does, key data structures, any subtle behavior or edge cases, and obvious risks. Use Markdown.`
	user := fmt.Sprintf("Language: %s\n\n```%s\n%s\n```", language, language, code)
	return p.ChatStream(ctx, []Message{
		{Role: "system", Content: system},
		{Role: "user", Content: user},
	}, onChunk)
}

// ExplainCode produces a Markdown explanation of the given code chunk.
func (p *Provider) ExplainCode(ctx context.Context, language, code string) (string, error) {
	if !p.Enabled() {
		return "", ErrDisabled
	}
	system := `You are a senior engineer. Explain the following code chunk to an experienced developer who is new to this codebase. Be concise (<=200 words). Cover: what it does, key data structures, any subtle behavior or edge cases, and obvious risks. Use Markdown.`
	user := fmt.Sprintf("Language: %s\n\n```%s\n%s\n```", language, language, code)
	return p.Chat(ctx, []Message{
		{Role: "system", Content: system},
		{Role: "user", Content: user},
	}, func(r *chatRequest) { r.MaxTokens = 800 })
}

// DiagnosePipeline takes pipeline + job log text and returns a Markdown root-cause analysis.
func (p *Provider) DiagnosePipeline(ctx context.Context, pipelineSummary, jobLogs string) (string, error) {
	if !p.Enabled() {
		return "", ErrDisabled
	}
	if len(jobLogs) > 20000 {
		// Keep tail (errors usually surface at the end).
		jobLogs = "... (head truncated) ...\n" + jobLogs[len(jobLogs)-20000:]
	}
	system := `You are a CI/CD diagnostic assistant. Given a failed pipeline summary and the failed job's log tail, produce a SHORT Markdown analysis (<=300 words) with:
1. **Root cause** (one sentence)
2. **Evidence** (quote the specific log lines that prove it, blockquote)
3. **Suggested fix** (concrete: file path, command, or config change)
If the cause is environmental (network, missing tool), say so explicitly.`
	user := fmt.Sprintf("Pipeline:\n%s\n\nJob logs (tail):\n```\n%s\n```", pipelineSummary, jobLogs)
	return p.Chat(ctx, []Message{
		{Role: "system", Content: system},
		{Role: "user", Content: user},
	}, func(r *chatRequest) { r.MaxTokens = 1200 })
}

// stripJSONFences removes ```json ... ``` wrappers if the model added them.
func stripJSONFences(s string) string {
	s = strings.TrimSpace(s)
	if strings.HasPrefix(s, "```") {
		// drop first line and the closing fence
		if i := strings.Index(s, "\n"); i >= 0 {
			s = s[i+1:]
		}
		if i := strings.LastIndex(s, "```"); i >= 0 {
			s = s[:i]
		}
	}
	return strings.TrimSpace(s)
}
