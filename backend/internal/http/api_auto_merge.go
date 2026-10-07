package http

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// Auto-merge — "merge this PR for me as soon as CI is green".
//
//   PUT  /api/repos/{owner}/{name}/pulls/{number}/auto-merge
//     body: {"style":"ff|squash|rebase","title":"...","body":"..."}
//   DELETE /api/repos/{owner}/{name}/pulls/{number}/auto-merge
//
// The pipeline-completion hook (see ci_hooks.go) walks armed PRs whenever a
// pipeline finishes and triggers the merge if the gate passes. If the head
// SHA moves between arm and pipeline completion (e.g. someone pushed more
// commits), the arm is dismissed automatically — never silently merge a
// different commit than the reviewer was looking at.

type enableAutoMergeReq struct {
	Style string `json:"style"` // ff | squash | rebase
	Title string `json:"title"` // squash commit title (optional)
	Body  string `json:"body"`  // squash commit body (optional)
}

func (h *Handler) handleEnableAutoMerge(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required to arm auto-merge")
		return
	}
	if pr.State != "open" {
		httpx.WriteError(w, http.StatusBadRequest, "auto-merge only valid on open PRs")
		return
	}
	if pr.IsDraft {
		httpx.WriteError(w, http.StatusBadRequest, "auto-merge requires the PR to be marked ready (not draft)")
		return
	}

	var req enableAutoMergeReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.Style == "" {
		req.Style = "ff"
	}

	// Snapshot the current source-branch head so we can detect mid-flight
	// pushes when the pipeline completes.
	var headSHA string
	if refs, err := h.Git.Snapshot(repo.OwnerUsername, repo.Name); err == nil {
		headSHA = refs["refs/heads/"+pr.SourceBranch]
	}

	if err := h.Store.EnableAutoMerge(r.Context(), pr.ID, store.AutoMergeArm{
		PRID:     pr.ID,
		Style:    req.Style,
		ByUserID: u.ID,
		Title:    strings.TrimSpace(req.Title),
		Body:     strings.TrimSpace(req.Body),
		HeadSHA:  headSHA,
	}); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}

	go h.Events.Emit(context.Background(), repo.ID, "pr.auto_merge.enabled", map[string]any{
		"pr":       toPRDTO(pr),
		"style":    req.Style,
		"armed_by": u.Username,
		"repo":     map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
	})

	// If the pipeline is ALREADY green, try the merge immediately so the
	// user doesn't have to wait for the next pipeline. Best-effort.
	go h.tryFireAutoMerge(repo, pr)

	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"armed":    true,
		"style":    req.Style,
		"armed_by": u.Username,
		"head_sha": headSHA,
	})
}

func (h *Handler) handleDisableAutoMerge(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	if err := h.Store.DisableAutoMerge(r.Context(), pr.ID); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "PR not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	go h.Events.Emit(context.Background(), repo.ID, "pr.auto_merge.disabled", map[string]any{
		"pr":          toPRDTO(pr),
		"disabled_by": u.Username,
		"repo":        map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
	})
	w.WriteHeader(http.StatusNoContent)
}

// OnPipelineComplete is the engine-side callback wired in main.go. When a
// pipeline reaches a terminal status, we walk every armed PR whose source
// branch matches and try to fire its auto-merge. Best-effort, never blocks.
//
// Failures are silent because there's no caller to surface them to —
// the user will notice their PR didn't merge and check manually.
func (h *Handler) OnPipelineComplete(ctx context.Context, pipelineID int64, status string) {
	if status != "success" {
		return
	}
	pipeline, err := h.Store.GetPipeline(ctx, pipelineID)
	if err != nil || pipeline == nil {
		return
	}
	branch := strings.TrimPrefix(pipeline.Ref, "refs/heads/")
	if branch == "" {
		return
	}
	prs, err := h.Store.ListArmedPRsForBranch(ctx, pipeline.RepoID, branch)
	if err != nil {
		return
	}
	repo, err := h.Store.GetRepoByID(ctx, pipeline.RepoID)
	if err != nil || repo == nil {
		return
	}
	for _, pr := range prs {
		h.tryFireAutoMerge(repo, pr)
	}
}

// tryFireAutoMerge checks the merge gate + pipeline status and merges if
// armed + ready. Idempotent — if the PR isn't armed, or the gate fails, or
// the latest pipeline isn't green yet, it's a no-op.
//
// Used in two places:
//
//  1. handleEnableAutoMerge (just after arming, in case CI is already green).
//  2. The CI engine's OnPipelineComplete hook for the source branch.
func (h *Handler) tryFireAutoMerge(repo *store.Repo, pr *store.PullRequest) {
	ctx, cancel := context.WithTimeout(context.Background(), 60_000_000_000) // 60s
	defer cancel()

	arm, err := h.Store.GetAutoMergeArm(ctx, pr.ID)
	if err != nil || arm == nil {
		return
	}

	// 1. Re-load the PR to make sure it hasn't been closed/merged out from
	//    under us during the wait.
	current, err := h.Store.GetPRByID(ctx, pr.ID)
	if err != nil || current == nil || current.State != "open" {
		return
	}

	// 2. Head-SHA drift check: if commits landed on the source branch since
	//    arming, dismiss the arm rather than merging a commit the reviewer
	//    never saw. (GitLab calls this "MR re-approval required after push";
	//    same intent, simpler implementation.)
	refs, err := h.Git.Snapshot(repo.OwnerUsername, repo.Name)
	if err != nil {
		return
	}
	currentHead := refs["refs/heads/"+current.SourceBranch]
	if currentHead != "" && arm.HeadSHA != "" && currentHead != arm.HeadSHA {
		_ = h.Store.DisableAutoMerge(ctx, pr.ID)
		go h.Events.Emit(context.Background(), repo.ID, "pr.auto_merge.dismissed", map[string]any{
			"pr":     toPRDTO(current),
			"reason": "source branch advanced past armed head",
		})
		return
	}

	// 3. Pipeline status: only merge when the most recent pipeline for the
	//    source branch head is success. If there's no pipeline at all
	//    (workflow.yaml doesn't exist), allow the merge — same behavior as
	//    GitLab's "Merge when pipeline succeeds" when no pipeline is
	//    required.
	pipelines, err := h.Store.ListPipelinesForCommit(ctx, repo.ID, currentHead)
	if err == nil && len(pipelines) > 0 {
		latest := pipelines[0] // store returns newest first
		if latest.Status != "success" {
			return // CI not green yet (or failed)
		}
	}

	// 4. Merge gate (required approvals + codeowners + threads). Admins can
	//    bypass; auto-merge inherits the same rule so an admin arming this
	//    on their own PR can still land.
	armedBy, err := h.Store.GetUserByID(ctx, arm.ByUserID)
	if err != nil || armedBy == nil {
		return
	}
	if !armedBy.IsAdmin {
		if reason, ok := h.checkMergeGate(ctx, repo.ID, current); !ok {
			// Gate not satisfied — leave the arm in place; we'll re-evaluate
			// the next time a reviewer approves or a thread is resolved.
			// Future enhancement: emit "blocked" event so UI shows why.
			_ = reason
			return
		}
	}

	// 5. Do the merge. Same path as handlePRAction → manual merge.
	style := gitsvc.MergeStyle(arm.Style)
	if style == "" {
		style = gitsvc.MergeFFOnly
	}
	title := arm.Title
	if title == "" {
		title = current.Title
	}
	commitMsg := title + "\n\n" + fmt.Sprintf("Merges PR #%d from %s into %s", current.Number, current.SourceBranch, current.TargetBranch)
	if arm.Body != "" {
		commitMsg = title + "\n\n" + arm.Body
	}

	mergeSHA, err := h.Git.Merge(
		repo.OwnerUsername, repo.Name,
		current.SourceBranch, current.TargetBranch,
		style, commitMsg,
		armedBy.Username, armedBy.Email,
	)
	if err != nil {
		// Most likely cause: non-FF and style=ff. Leave the arm; a human
		// can switch style + re-arm or merge manually.
		return
	}

	if err := h.Store.UpdatePRState(ctx, current.ID, "merged", mergeSHA); err != nil {
		return
	}
	_ = h.Store.DisableAutoMerge(ctx, pr.ID)

	go h.Events.Emit(context.Background(), repo.ID, "pr.auto_merged", map[string]any{
		"pr":           toPRDTO(current),
		"merge_commit": mergeSHA,
		"armed_by":     armedBy.Username,
		"repo":         map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
	})
}
