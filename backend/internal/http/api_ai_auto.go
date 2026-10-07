package http

import (
	"context"
	"log/slog"
	"os"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

// AI-native auto-actions: server-side hooks that fire AI when the user does
// the thing the AI should help with — rather than waiting for the user to
// click an "AI review" button. Each is opt-in via env var so an unconfigured
// or rate-limited AI provider can't surprise users with quota usage.
//
//   FORGED_AI_AUTO_REVIEW_PRS=true       — review every new PR on open
//   FORGED_AI_AUTO_DIAGNOSE_FAILURES=true — diagnose failed CI jobs
//
// The same FORGED_AI_API_KEY gate from the AI provider applies on top — if
// the key is unset, every auto-action is a silent no-op.

// envFlag reads a boolean-ish env var. Empty / "0" / "false" → false;
// anything else → true. We use this instead of strconv.ParseBool so a typo
// like "FORGED_AI_AUTO_REVIEW_PRS=yes" still does what the operator obviously
// meant.
func envFlag(name string) bool {
	v := strings.ToLower(strings.TrimSpace(os.Getenv(name)))
	switch v {
	case "", "0", "false", "no", "off":
		return false
	default:
		return true
	}
}

// maybeAutoAIReview runs an AI review immediately after PR open, if the env
// var is set AND the AI provider is configured. Comments are persisted under
// the PR author's userID with a strong "🤖 AI review" prefix so they're
// obviously machine-generated; future iteration will introduce a synthetic
// bot user (see TODO below).
//
// All errors are logged and swallowed — auto-review must NEVER fail PR open.
func (h *Handler) maybeAutoAIReview(repo *store.Repo, pr *store.PullRequest, prAuthor *store.User) {
	if !envFlag("FORGED_AI_AUTO_REVIEW_PRS") {
		return
	}
	if !h.ai.Enabled() {
		return
	}
	// Don't auto-review drafts. The author is still iterating; reviewing now
	// just wastes tokens and litters the eventual real review with stale
	// comments from old diff states.
	if pr.IsDraft {
		return
	}

	// Use a 60s timeout — plenty for a typical PR diff; bounded so a hung
	// upstream API can't pin a goroutine forever.
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	defer cancel()

	cd, err := h.git.Compare(repo.OwnerUsername, repo.Name, pr.TargetBranch, pr.SourceBranch)
	if err != nil {
		slog.Info("ai auto-review: compare failed", "pr", pr.ID, "err", err)
		return
	}

	var diff strings.Builder
	for _, f := range cd.Files {
		diff.WriteString("diff --git a/" + f.From + " b/" + f.To + "\n")
		diff.WriteString(f.Patch)
		diff.WriteString("\n")
	}
	if diff.Len() == 0 {
		// Empty diff (e.g., merge of identical branches) — nothing to review.
		return
	}

	comments, err := h.ai.ReviewPR(ctx, pr.Title, pr.Description, diff.String())
	if err != nil {
		slog.Info("ai auto-review: AI call failed", "pr", pr.ID, "err", err)
		return
	}
	if len(comments) == 0 {
		return
	}

	// Persist as PR review comments under the PR author. We deliberately do
	// NOT inflate the PR's pr_reviewers state — the AI is not a reviewer,
	// it's a tool that posts comments.
	//
	// TODO: when forged adds a synthetic "forged-ai" system user, switch the
	// author from prAuthor.ID to that bot's user ID. Doing it today would
	// require a schema migration to add the bot user idempotently, which is
	// out of scope for this AI-auto hook.
	wrote := 0
	for _, c := range comments {
		body := "**🤖 AI review** [" + c.Severity + "]\n\n" + c.Body
		if _, err := h.store.AddReviewComment(ctx, pr.ID, prAuthor.ID, c.File, c.Line, "new", body); err != nil {
			slog.Info("ai auto-review: persist comment failed", "pr", pr.ID, "err", err)
			continue
		}
		wrote++
	}
	slog.Info("ai auto-review: posted", "pr", pr.ID, "comments", wrote, "model", h.ai.Model())

	// Emit a webhook event so external systems can react (e.g., a Slack
	// integration could announce "AI reviewed PR #N — N findings").
	h.events.Emit(ctx, repo.ID, "pr.ai_review", map[string]any{
		"pr":       toPRDTO(pr),
		"comments": wrote,
		"model":    h.ai.Model(),
		"repo": map[string]any{
			"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name,
		},
	})
}
