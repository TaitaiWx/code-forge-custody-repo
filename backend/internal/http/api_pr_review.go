package http

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// checkMergeGate runs the full set of branch-protection-driven merge rules and
// returns (humanReason, ok=true) when the merge can proceed, or
// (humanReason, ok=false) when it must be blocked.
//
// Rules, in order:
//
//  1. require_pr (legacy)
//     ANY reviewer requested changes              → BLOCK
//     ≥1 reviewer assigned but 0 approvals        → BLOCK (legacy "needs an approval")
//  2. required_approvals (new in migration 0020)
//     approvals < required_approvals              → BLOCK
//  3. require_codeowner_review
//     any codeowner-required reviewer not approved → BLOCK
//  4. require_threads_resolved
//     ≥1 unresolved review thread                 → BLOCK
//
// All four are skipped if no Protection matches the target branch — i.e. the
// PR's target branch is not protected.
func (h *Handler) checkMergeGate(ctx context.Context, repoID int64, pr *store.PullRequest) (string, bool) {
	prot, _ := h.Store.MatchProtection(ctx, repoID, pr.TargetBranch)
	if prot == nil {
		return "", true
	}

	rs, _ := h.Store.PRReviewState(ctx, pr.ID)

	if prot.RequirePR {
		if rs.ChangesRequested > 0 {
			return "at least one reviewer requested changes", false
		}
		if rs.Total > 0 && rs.Approved == 0 {
			return "at least one reviewer approval required", false
		}
	}

	if prot.RequiredApprovals > 0 && rs.Approved < prot.RequiredApprovals {
		return fmt.Sprintf("need %d approvals; have %d", prot.RequiredApprovals, rs.Approved), false
	}

	if prot.RequireCodeownerReview && rs.CodeownerTotal > 0 && rs.CodeownerApproved < rs.CodeownerTotal {
		missing := rs.CodeownerTotal - rs.CodeownerApproved
		return fmt.Sprintf("%d codeowner approval%s missing", missing, plural(missing)), false
	}

	if prot.RequireThreadsResolved {
		n, _ := h.Store.UnresolvedThreadCount(ctx, pr.ID)
		if n > 0 {
			return fmt.Sprintf("%d unresolved review thread%s", n, plural(n)), false
		}
	}

	return "", true
}

func plural(n int) string {
	if n == 1 {
		return ""
	}
	return "s"
}

// ---- batch review submission ------------------------------------------------

type submitReviewReq struct {
	// Verdict the reviewer is recording with this submission. Required.
	//   approve         — moves reviewer state to "approved"
	//   request_changes — moves reviewer state to "changes_requested"
	//   comment         — records a review without changing reviewer state
	Verdict string `json:"verdict"`

	// Top-level review body (markdown). Optional but recommended.
	Body string `json:"body"`

	// Inline comments to attach. Each comment must have File and Body; Line is
	// the 1-based line number on the new side (Side="new") or the old side.
	// StartLine is optional and lets the comment cover a range — useful for
	// suggestions that span multiple lines.
	Comments []submitReviewCommentReq `json:"comments"`
}

type submitReviewCommentReq struct {
	File      string `json:"file"`
	Line      int    `json:"line"`
	StartLine int    `json:"start_line"`
	Side      string `json:"side"`
	Body      string `json:"body"`
}

// handleSubmitReview persists a batch review: one pr_reviews row, N
// pr_review_comments rows, and (if verdict != "comment") an upsert into
// pr_reviewers for the reviewer's new decision. The whole thing is one
// transaction; partial success is not possible.
func (h *Handler) handleSubmitReview(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())

	if !h.Store.CanRead(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "read access required to review")
		return
	}

	var req submitReviewReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	req.Verdict = strings.TrimSpace(strings.ToLower(req.Verdict))
	switch req.Verdict {
	case "approve", "request_changes", "comment":
	default:
		httpx.WriteError(w, http.StatusBadRequest, "verdict must be one of: approve, request_changes, comment")
		return
	}
	// A "comment" verdict with no body and no inline comments is a no-op the
	// reviewer probably didn't mean to send — reject it so the UI can't
	// accidentally double-submit.
	if req.Verdict == "comment" && strings.TrimSpace(req.Body) == "" && len(req.Comments) == 0 {
		httpx.WriteError(w, http.StatusBadRequest, "empty review (no verdict, no body, no inline comments)")
		return
	}

	// Validate inline comments before we begin the transaction so we don't
	// half-commit anything.
	pending := make([]store.PendingComment, 0, len(req.Comments))
	for i, c := range req.Comments {
		if strings.TrimSpace(c.File) == "" {
			httpx.WriteError(w, http.StatusBadRequest, fmt.Sprintf("comment[%d]: file required", i))
			return
		}
		if strings.TrimSpace(c.Body) == "" {
			httpx.WriteError(w, http.StatusBadRequest, fmt.Sprintf("comment[%d]: body required", i))
			return
		}
		if c.Line < 0 || c.Line > 10_000_000 {
			httpx.WriteError(w, http.StatusBadRequest, fmt.Sprintf("comment[%d]: line out of range", i))
			return
		}
		if c.StartLine > c.Line {
			httpx.WriteError(w, http.StatusBadRequest, fmt.Sprintf("comment[%d]: start_line must be ≤ line", i))
			return
		}
		side := c.Side
		if side != "old" && side != "new" {
			side = "new"
		}
		pending = append(pending, store.PendingComment{
			File:      c.File,
			Line:      c.Line,
			StartLine: c.StartLine,
			Side:      side,
			Body:      c.Body,
		})
	}

	// Record the head SHA the reviewer saw. This is the SHA of the PR's
	// source-branch tip at the moment of submission. Future force-pushes
	// can then dismiss this approval if the protection asks for it.
	var headSHA string
	if refs, err := h.Git.Snapshot(repo.OwnerUsername, repo.Name); err == nil {
		headSHA = refs["refs/heads/"+pr.SourceBranch]
	}

	review, comments, err := h.Store.SubmitPRReview(
		r.Context(), pr.ID, u.ID,
		req.Verdict, req.Body, headSHA,
		pending,
	)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}

	// One notification per submission instead of N — that's the whole point
	// of batching. Fire-and-forget so the API stays responsive.
	go h.Events.Emit(context.Background(), repo.ID, "pr.review.submitted", map[string]any{
		"pr":         toPRDTO(pr),
		"review_id":  review.ID,
		"verdict":    review.Verdict,
		"reviewer":   u.Username,
		"comment_ct": len(comments),
		"repo":       map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
	})

	commentDTOs := make([]httpx.ReviewDTO, 0, len(comments))
	for _, c := range comments {
		if c.AuthorName == "" {
			c.AuthorName = u.Username
		}
		commentDTOs = append(commentDTOs, httpx.ToReviewDTO(c))
	}
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{
		"review":   batchReviewDTO(review, u.Username),
		"comments": commentDTOs,
	})
}

// ---- thread resolve / unresolve --------------------------------------------

type threadActionReq struct {
	File string `json:"file"`
	Line int    `json:"line"`
}

// handleResolveThread marks every comment with (file, line) as resolved.
// Any participant in the PR (reader+) can resolve. Idempotent: resolving
// an already-resolved thread is a 200 with affected=0, not an error.
func (h *Handler) handleResolveThread(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanRead(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "read access required")
		return
	}
	var req threadActionReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if strings.TrimSpace(req.File) == "" {
		httpx.WriteError(w, http.StatusBadRequest, "file required")
		return
	}
	n, err := h.Store.ResolveReviewThread(r.Context(), pr.ID, req.File, req.Line, u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"affected": n, "resolved": true})
}

// handleUnresolveThread is the inverse of handleResolveThread.
func (h *Handler) handleUnresolveThread(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanRead(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "read access required")
		return
	}
	var req threadActionReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if strings.TrimSpace(req.File) == "" {
		httpx.WriteError(w, http.StatusBadRequest, "file required")
		return
	}
	n, err := h.Store.UnresolveReviewThread(r.Context(), pr.ID, req.File, req.Line)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"affected": n, "resolved": false})
}

// ---- list batch reviews -----------------------------------------------------

// handleListReviews returns the chronological batch-review log for a PR.
// Each entry collects one reviewer's submission: verdict, body, head_sha,
// and submission timestamp. Inline comments are reachable via
// /repos/.../prs/{n}/reviews (the existing handleListReviewComments).
func (h *Handler) handleListReviews(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	// loadPR enforces visibility (anon on private → 401). The CanRead
	// recheck must tolerate u == nil for public-repo anonymous calls;
	// dereferencing u.ID without the nil guard panics the goroutine + the
	// recover middleware drops the request mid-flight (empty reply on the
	// client). This is the kind of bug unit tests miss and scenario tests
	// catch.
	uid, isAdmin := httpx.UIDFromAuth(r)
	if !h.Store.CanRead(r.Context(), repo, uid, isAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "read access required")
		return
	}
	reviews, err := h.Store.ListPRReviews(r.Context(), pr.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	// Hydrate usernames. List is typically short (≤ N reviewers ≈ 5) so a
	// single users-by-id lookup is fine here.
	out := make([]map[string]any, 0, len(reviews))
	for _, rv := range reviews {
		uname := ""
		if author, err := h.Store.GetUserByID(r.Context(), rv.AuthorID); err == nil && author != nil {
			uname = author.Username
		}
		out = append(out, batchReviewDTO(rv, uname))
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

// ---- dismiss reviewer verdict ----------------------------------------------

type dismissReviewReq struct {
	Reason string `json:"reason"`
}

// handleDismissReview clears a reviewer's verdict (forcing it back to pending)
// and records an audit row. Only repo writers + admins can dismiss; the
// dismisser may or may not be the reviewer themselves (a reviewer can dismiss
// their own prior verdict — that's how "rescind my approval" works).
func (h *Handler) handleDismissReview(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required to dismiss reviews")
		return
	}

	reviewerIDStr := chi.URLParam(r, "user_id")
	reviewerID, err := strconv.ParseInt(reviewerIDStr, 10, 64)
	if err != nil || reviewerID <= 0 {
		httpx.WriteError(w, http.StatusBadRequest, "invalid user_id")
		return
	}

	var req dismissReviewReq
	_ = json.NewDecoder(r.Body).Decode(&req) // optional body
	reason := strings.TrimSpace(req.Reason)
	if reason == "" {
		reason = "dismissed by " + u.Username
	}

	if err := h.Store.DismissReview(r.Context(), pr.ID, reviewerID, u.ID, reason); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "reviewer not found on this PR")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}

	go h.Events.Emit(context.Background(), repo.ID, "pr.review.dismissed", map[string]any{
		"pr":           toPRDTO(pr),
		"reviewer":     reviewerID,
		"dismissed_by": u.Username,
		"reason":       reason,
		"repo":         map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
	})

	w.WriteHeader(http.StatusNoContent)
}

// ---- DTOs ------------------------------------------------------------------

func batchReviewDTO(r *store.PRReview, authorName string) map[string]any {
	return map[string]any{
		"id":           r.ID,
		"pr_id":        r.PRID,
		"author_id":    r.AuthorID,
		"author":       authorName,
		"verdict":      r.Verdict,
		"body":         r.Body,
		"head_sha":     r.HeadSHA,
		"submitted_at": r.SubmittedAt,
	}
}
