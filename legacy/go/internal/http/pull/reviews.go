package pull

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"os"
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
// Organization minimums, code owner reviews and repository approval counts
// apply to all merges. The legacy approval and thread checks retain their
// existing administrator bypass.
func (h *Handler) checkMergeGate(ctx context.Context, repo *store.Repo, pr *store.PullRequest,
	base, head, proposed string, bypassLegacy bool) (string, bool) {
	if repo.OrgID != nil {
		minimum, err := h.OrganizationApprovalMinimum(ctx, repo, pr.TargetBranch)
		if err != nil {
			return "could not verify the organization approval policy", false
		}
		if minimum > 0 {
			if head == "" {
				return "could not verify the source commit for organization approvals", false
			}
			count, err := h.Store.GroupApprovalCount(ctx, repo.ID, pr.ID, head)
			if err != nil {
				return "could not verify organization approvals", false
			}
			if count < minimum {
				return fmt.Sprintf("need %d organization approvals; have %d", minimum, count), false
			}
		}
	}
	prot, err := h.Store.MatchProtection(ctx, repo.ID, pr.TargetBranch)
	if err != nil {
		return "could not verify branch protection", false
	}
	if prot == nil {
		return "", true
	}
	if prot.RequireCodeownerReview {
		if reason, ok := h.codeownerGate(ctx, repo, pr, base, head, proposed); !ok {
			return reason, false
		}
	}
	if prot.RequiredApprovals > 0 {
		if head == "" {
			return "could not verify the source commit for required approvals", false
		}
		reviews, err := h.Store.ReviewApproversAtHead(ctx, pr.ID, head)
		if err != nil {
			return "could not verify required approvals", false
		}
		count := 0
		for _, reviewer := range reviews {
			if reviewer.UserID != pr.AuthorID && h.Store.CanWrite(ctx, repo, reviewer.UserID, reviewer.IsAdmin) {
				count++
			}
		}
		if count < prot.RequiredApprovals {
			return fmt.Sprintf("need %d approvals; have %d", prot.RequiredApprovals, count), false
		}
	}
	if bypassLegacy {
		return "", true
	}

	var reviewedHead string
	if prot.DismissStaleOnPush || pr.SourceRepoID != 0 {
		if head == "" {
			return "could not verify the source commit for approvals", false
		}
		reviewedHead = head
	}
	rs, err := h.Store.PRReviewStateAtHead(ctx, pr.ID, reviewedHead)
	if err != nil {
		return "could not verify review state", false
	}

	if prot.RequirePR {
		if rs.ChangesRequested > 0 {
			return "at least one reviewer requested changes", false
		}
		total := rs.Total
		if prot.RequireCodeownerReview {
			total -= rs.CodeownerTotal
		}
		if total > 0 && rs.Approved == 0 {
			return "at least one reviewer approval required", false
		}
	}

	if prot.RequireThreadsResolved {
		n, err := h.Store.UnresolvedThreadCount(ctx, pr.ID)
		if err != nil {
			return "could not verify unresolved review threads", false
		}
		if n > 0 {
			return fmt.Sprintf("%d unresolved review thread%s", n, plural(n)), false
		}
	}

	return "", true
}

func (h *Handler) reviewHead(repo *store.Repo, pr *store.PullRequest) string {
	if strings.HasPrefix(pr.SourceBranch, "refs/forks/") {
		commits, err := h.Git.Commits(repo.OwnerUsername, repo.Name, pr.SourceBranch, 1)
		if err == nil && len(commits) == 1 {
			return commits[0].Hash
		}
		return ""
	}
	head, _ := h.Git.BranchCommit(repo.OwnerUsername, repo.Name, pr.SourceBranch)
	return head
}

func (h *Handler) lockReviewWrite(w http.ResponseWriter, r *http.Request, repoID int64) *os.File {
	lock, err := h.Git.LockMergeQueue(r.Context(), repoID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not lock repository review state")
	}
	return lock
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
	HeadSHA string `json:"head_sha"`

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

// SubmitReview persists a batch review: one pr_reviews row, N
// pr_review_comments rows, and (if verdict != "comment") an upsert into
// pr_reviewers for the reviewer's new decision. The whole thing is one
// transaction; partial success is not possible.
func (h *Handler) SubmitReview(w http.ResponseWriter, r *http.Request) {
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

	if req.Verdict != "comment" {
		lock := h.lockReviewWrite(w, r, repo.ID)
		if lock == nil {
			return
		}
		defer lock.Close()
	}
	headSHA, ok := h.reviewedHead(w, r, repo, pr, req.HeadSHA, req.Verdict != "comment")
	if !ok {
		return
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
	if req.Verdict == "approve" {
		go h.tryFireAutoMerge(repo, pr)
	}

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

func (h *Handler) reviewedHead(w http.ResponseWriter, r *http.Request, repo *store.Repo,
	pr *store.PullRequest, expected string, decision bool) (string, bool) {
	if decision && expected == "" {
		if repo.OrgID != nil {
			minimum, err := h.OrganizationApprovalMinimum(r.Context(), repo, pr.TargetBranch)
			if err != nil {
				httpx.WriteError(w, http.StatusServiceUnavailable, "could not verify the organization approval policy")
				return "", false
			}
			if minimum > 0 {
				httpx.WriteError(w, http.StatusBadRequest, "head_sha is required for a decision under the organization approval policy")
				return "", false
			}
		}
		if pr.SourceRepoID != 0 {
			workflow, err := h.Store.MergeQueueWorkflow(r.Context(), repo.ID, pr.TargetBranch)
			if err != nil {
				httpx.WriteError(w, http.StatusServiceUnavailable, "could not verify merge queue settings")
				return "", false
			}
			if workflow != "" {
				httpx.WriteError(w, http.StatusBadRequest, "head_sha is required for a decision on a queued fork pull request")
				return "", false
			}
		}
		protection, err := h.Store.MatchProtection(r.Context(), repo.ID, pr.TargetBranch)
		if err != nil {
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not verify branch protection")
			return "", false
		}
		if protection != nil && (protection.RequireCodeownerReview || protection.RequiredApprovals > 0) {
			httpx.WriteError(w, http.StatusBadRequest, "head_sha is required for a decision on this branch")
			return "", false
		}
	}
	head := h.reviewHead(repo, pr)
	if expected != "" && expected != head {
		httpx.WriteError(w, http.StatusConflict, "source commit changed; refresh the pull request before reviewing")
		return "", false
	}
	return head, true
}

// ---- thread resolve / unresolve --------------------------------------------

type threadActionReq struct {
	File string `json:"file"`
	Line int    `json:"line"`
}

// ResolveThread marks every comment with (file, line) as resolved.
// Any participant in the PR (reader+) can resolve. Idempotent: resolving
// an already-resolved thread is a 200 with affected=0, not an error.
func (h *Handler) ResolveThread(w http.ResponseWriter, r *http.Request) {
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

// UnresolveThread is the inverse of ResolveThread.
func (h *Handler) UnresolveThread(w http.ResponseWriter, r *http.Request) {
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

// ListReviews returns the chronological batch-review log for a PR.
// Each entry collects one reviewer's submission: verdict, body, head_sha,
// and submission timestamp. Inline comments are reachable via
// /repos/.../prs/{n}/reviews (the existing ListReviewComments).
func (h *Handler) ListReviews(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	// LoadPR enforces visibility (anon on private → 401). The CanRead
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

// DismissReview clears a reviewer's verdict (forcing it back to pending)
// and records an audit row. Only repo writers + admins can dismiss; the
// dismisser may or may not be the reviewer themselves (a reviewer can dismiss
// their own prior verdict — that's how "rescind my approval" works).
func (h *Handler) DismissReview(w http.ResponseWriter, r *http.Request) {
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

	lock := h.lockReviewWrite(w, r, repo.ID)
	if lock == nil {
		return
	}
	defer lock.Close()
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
