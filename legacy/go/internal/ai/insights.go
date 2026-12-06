package ai

import (
	"context"
	"encoding/json"
	"fmt"
	"strings"
)

// languageDirective maps the UI language hint to a prompt instruction. Empty
// or unknown hints fall back to "match the input", which keeps Chinese PRs
// answered in Chinese and English PRs in English.
func languageDirective(lang string) string {
	switch strings.ToLower(strings.TrimSpace(lang)) {
	case "zh", "zh-cn", "zh-hans":
		return "Write every prose field in Simplified Chinese."
	case "en", "en-us":
		return "Write every prose field in English."
	default:
		return "Write every prose field in the same language as the PR title/description (English if unclear)."
	}
}

// ---- Stale PR nudge ---------------------------------------------------------

// PRReviewerState is one requested reviewer and where they stand.
type PRReviewerState struct {
	Username string `json:"username"`
	State    string `json:"state"` // pending | approved | changes_requested
}

// StalePRInput is everything the model needs to explain why a PR is stuck.
// The HTTP layer gathers it from the store + git; nothing here touches I/O.
type StalePRInput struct {
	Repo          string
	Number        int
	Title         string
	Description   string
	Author        string
	SourceBranch  string
	TargetBranch  string
	IsDraft       bool
	DaysOpen      int
	DaysIdle      int // days since the last comment/review/update
	Reviewers     []PRReviewerState
	CommentCount  int
	FilesChanged  []string
	Additions     int
	Deletions     int
	LastActivity  string // short human summary of the last event, may be empty
	PipelineState string // latest pipeline status on the source branch, may be empty
	Lang          string // "zh" | "en" | "" (match input)
}

// StalePRNudge is the structured answer: a review comment for the author and
// a short chat message the team lead can paste to the blocking reviewer.
type StalePRNudge struct {
	Headline      string `json:"headline"`
	BlockedOn     string `json:"blocked_on"` // author | reviewer | ci | scope | unknown
	ReviewComment string `json:"review_comment"`
	NudgeMessage  string `json:"nudge_message"`
	NextAction    string `json:"next_action"`
}

const stalePRSystem = `You are an engineering lead helping a team unblock a pull request that has stalled.
Given the PR metadata, figure out what it is most likely blocked on, then write:
1. a concrete, non-snarky review comment (Markdown, 3-8 lines) telling the author the next 1-2 actions;
2. a short, friendly chat nudge (<= 4 sentences, plain text, no Markdown) the team lead can paste into DingTalk/Feishu/Slack to the person who needs to act, @-mentioning them by username.

Output STRICT JSON only — a single object with keys:
"headline" (one sentence summary, e.g. "PR #12 idle 9 days — waiting on @bob's review"),
"blocked_on" (one of "author", "reviewer", "ci", "scope", "unknown"),
"review_comment" (Markdown string),
"nudge_message" (plain string),
"next_action" (one sentence telling the team lead what to do now).
Base every claim on the supplied data; do not invent reviewers or files.`

// NudgeStalePR asks the model why a PR is stuck and drafts a review comment
// plus a reviewer nudge. Returns ErrDisabled when no API key is configured.
func (p *Provider) NudgeStalePR(ctx context.Context, in StalePRInput) (*StalePRNudge, error) {
	if !p.Enabled() {
		return nil, ErrDisabled
	}
	var b strings.Builder
	fmt.Fprintf(&b, "Repository: %s\n", in.Repo)
	fmt.Fprintf(&b, "PR #%d: %s\n", in.Number, in.Title)
	fmt.Fprintf(&b, "Author: @%s\n", in.Author)
	fmt.Fprintf(&b, "Branches: %s -> %s\n", in.SourceBranch, in.TargetBranch)
	if in.IsDraft {
		b.WriteString("Draft: yes\n")
	}
	fmt.Fprintf(&b, "Days open: %d\nDays since last activity: %d\n", in.DaysOpen, in.DaysIdle)
	if in.LastActivity != "" {
		fmt.Fprintf(&b, "Last activity: %s\n", in.LastActivity)
	}
	if len(in.Reviewers) == 0 {
		b.WriteString("Requested reviewers: (none)\n")
	} else {
		b.WriteString("Requested reviewers:\n")
		for _, r := range in.Reviewers {
			fmt.Fprintf(&b, "  - @%s: %s\n", r.Username, r.State)
		}
	}
	fmt.Fprintf(&b, "Conversation comments: %d\n", in.CommentCount)
	if in.PipelineState != "" {
		fmt.Fprintf(&b, "Latest pipeline on source branch: %s\n", in.PipelineState)
	}
	fmt.Fprintf(&b, "Diff size: +%d -%d across %d files\n", in.Additions, in.Deletions, len(in.FilesChanged))
	files := in.FilesChanged
	if len(files) > 30 {
		files = files[:30]
	}
	for _, f := range files {
		fmt.Fprintf(&b, "  - %s\n", f)
	}
	if len(in.FilesChanged) > 30 {
		fmt.Fprintf(&b, "  ... and %d more\n", len(in.FilesChanged)-30)
	}
	desc := in.Description
	if len(desc) > 1500 {
		desc = desc[:1500] + "\n... (truncated)"
	}
	fmt.Fprintf(&b, "\nDescription:\n%s\n", desc)

	resp, err := p.Chat(ctx, []Message{
		{Role: "system", Content: stalePRSystem + "\n" + languageDirective(in.Lang)},
		{Role: "user", Content: b.String()},
	}, func(r *chatRequest) { r.MaxTokens = 900 })
	if err != nil {
		return nil, err
	}
	resp = stripJSONFences(resp)
	var out StalePRNudge
	if err := json.Unmarshal([]byte(resp), &out); err != nil {
		return nil, fmt.Errorf("parse AI nudge: %w (response: %s)", err, truncate(resp, 200))
	}
	if out.BlockedOn == "" {
		out.BlockedOn = "unknown"
	}
	return &out, nil
}

// ---- Risk files -------------------------------------------------------------

// RiskFileInput is one high-churn file fed to the model.
type RiskFileInput struct {
	Path         string `json:"path"`
	Commits      int    `json:"commits"`
	Authors      int    `json:"authors"`
	HasTestPair  bool   `json:"has_test_pair"`
	LastModified string `json:"last_modified"`
}

// RiskPick is one file the model flagged.
type RiskPick struct {
	Path               string `json:"path"`
	WhyRisky           string `json:"why_risky"`
	RefactorSuggestion string `json:"refactor_suggestion"`
}

// RiskReport is the structured answer of RankRiskFiles.
type RiskReport struct {
	Headline string     `json:"headline"`
	Picks    []RiskPick `json:"picks"`
}

const riskFilesSystem = `You are a staff engineer looking for refactor candidates. The user lists the highest-churn files in a recent window, with commit count, distinct author count, and whether a matching test file exists.
Pick the 2-5 riskiest files (prefer high churn AND no test pair AND many authors). For each give:
(a) why it is risky, 1-2 sentences grounded in the numbers;
(b) a concrete refactor or test-adding suggestion, 1-3 sentences, guessing what the file does from its path.

Output STRICT JSON only — a single object with keys "headline" (one sentence summary) and "picks" (array of objects with "path", "why_risky", "refactor_suggestion"). Only use paths from the list.`

// RankRiskFiles asks the model to flag the riskiest of the supplied churn
// rows and propose refactors. An empty file list short-circuits without a
// model call. Picks referencing paths not in the input are dropped.
func (p *Provider) RankRiskFiles(ctx context.Context, repo string, lookbackDays int, files []RiskFileInput, lang string) (*RiskReport, error) {
	if !p.Enabled() {
		return nil, ErrDisabled
	}
	if len(files) == 0 {
		return &RiskReport{Picks: []RiskPick{}}, nil
	}
	var b strings.Builder
	fmt.Fprintf(&b, "Repository: %s\nLookback: %d days\nTop-churn files:\n", repo, lookbackDays)
	known := make(map[string]bool, len(files))
	for _, f := range files {
		known[f.Path] = true
		fmt.Fprintf(&b, "  %s (commits=%d, authors=%d, has_test_pair=%t, last_modified=%s)\n",
			f.Path, f.Commits, f.Authors, f.HasTestPair, f.LastModified)
	}
	directive := languageDirective(lang)
	if lang == "" {
		directive = "Write every prose field in English."
	}
	resp, err := p.Chat(ctx, []Message{
		{Role: "system", Content: riskFilesSystem + "\n" + directive},
		{Role: "user", Content: b.String()},
	}, func(r *chatRequest) { r.MaxTokens = 1200 })
	if err != nil {
		return nil, err
	}
	resp = stripJSONFences(resp)
	var out RiskReport
	if err := json.Unmarshal([]byte(resp), &out); err != nil {
		return nil, fmt.Errorf("parse AI risk report: %w (response: %s)", err, truncate(resp, 200))
	}
	picks := make([]RiskPick, 0, len(out.Picks))
	for _, pk := range out.Picks {
		if known[pk.Path] {
			picks = append(picks, pk)
		}
	}
	out.Picks = picks
	return &out, nil
}
