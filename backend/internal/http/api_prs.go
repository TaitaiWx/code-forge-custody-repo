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
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
)

type prDTO struct {
	ID           int64   `json:"id"`
	Number       int     `json:"number"`
	Title        string  `json:"title"`
	Description  string  `json:"description"`
	SourceBranch string  `json:"source_branch"`
	TargetBranch string  `json:"target_branch"`
	State        string  `json:"state"`
	IsDraft      bool    `json:"is_draft"`
	Author       string  `json:"author"`
	MergeCommit  string  `json:"merge_commit,omitempty"`
	CreatedAt    string  `json:"created_at"`
	UpdatedAt    string  `json:"updated_at"`
	ClosedAt     *string `json:"closed_at,omitempty"`

	// Auto-merge (migration 0024). Populated only by handleGetPR — list
	// endpoints leave this nil to keep payloads small.
	AutoMerge *autoMergeDTO `json:"auto_merge,omitempty"`
}

type autoMergeDTO struct {
	Style    string `json:"style"`
	ArmedBy  string `json:"armed_by"`
	ArmedAt  string `json:"armed_at"`
	HeadSHA  string `json:"head_sha"`
}

func toPRDTO(p *store.PullRequest) prDTO {
	d := prDTO{
		ID:           p.ID,
		Number:       p.Number,
		Title:        p.Title,
		Description:  p.Description,
		SourceBranch: p.SourceBranch,
		TargetBranch: p.TargetBranch,
		State:        p.State,
		IsDraft:      p.IsDraft,
		Author:       p.AuthorName,
		MergeCommit:  p.MergeCommit,
		CreatedAt:    p.CreatedAt.Format("2006-01-02T15:04:05Z"),
		UpdatedAt:    p.UpdatedAt.Format("2006-01-02T15:04:05Z"),
	}
	if p.ClosedAt != nil {
		s := p.ClosedAt.Format("2006-01-02T15:04:05Z")
		d.ClosedAt = &s
	}
	return d
}

func (h *Handler) handleListPRs(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	state := r.URL.Query().Get("state")
	if state == "" {
		state = "open"
	}
	prs, err := h.store.ListPRs(r.Context(), repo.ID, state)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]prDTO, 0, len(prs))
	for _, p := range prs {
		out = append(out, toPRDTO(p))
	}
	writeJSON(w, http.StatusOK, out)
}

// createPRReq accepts both forged's native field names and GitHub's
// (`head`/`base`, plus `body` for description). Whichever pair the caller
// provides wins; mixing is allowed.
type createPRReq struct {
	Title        string `json:"title"`
	Description  string `json:"description"`
	Body         string `json:"body"` // GitHub-compat alias for description
	SourceBranch string `json:"source_branch"`
	TargetBranch string `json:"target_branch"`
	Head         string `json:"head"` // GitHub-compat alias for source_branch
	Base         string `json:"base"` // GitHub-compat alias for target_branch
}

func (r *createPRReq) normalize() {
	if r.SourceBranch == "" && r.Head != "" {
		r.SourceBranch = r.Head
	}
	if r.TargetBranch == "" && r.Base != "" {
		r.TargetBranch = r.Base
	}
	if r.Description == "" && r.Body != "" {
		r.Description = r.Body
	}
}

func (h *Handler) handleCreatePR(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	var req createPRReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	req.normalize()
	if req.TargetBranch == "" {
		req.TargetBranch = repo.DefaultBranch
	}
	// Validate both branches exist.
	if _, err := h.git.Compare(repo.OwnerUsername, repo.Name, req.TargetBranch, req.SourceBranch); err != nil {
		writeError(w, http.StatusBadRequest, "branch error: "+err.Error())
		return
	}
	pr, err := h.store.CreatePR(r.Context(), repo.ID, u.ID, req.Title, req.Description, req.SourceBranch, req.TargetBranch)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	go h.events.Emit(context.Background(), repo.ID, "pr.opened", map[string]any{
		"pr":   toPRDTO(pr),
		"repo": map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
	})
	h.store.RecordActivity(r.Context(), repo.ID, u.ID, "pr.opened", map[string]any{
		"pr": toPRDTO(pr), "repo": map[string]any{"owner": repo.OwnerUsername, "name": repo.Name},
	})
	// Notify watchers + auto-request CODEOWNERS-matched reviewers (best-effort).
	go h.notifyPROpened(repo, pr, u.ID)
	go h.assignCodeowners(repo, pr)
	// AI auto-review (opt-in, default off). Runs in background — failures are
	// silent so a misconfigured AI never blocks PR open.
	go h.maybeAutoAIReview(repo, pr, u)
	writeJSON(w, http.StatusCreated, toPRDTO(pr))
}

// notifyPROpened notifies repo watchers (excluding the author) of a new PR.
func (h *Handler) notifyPROpened(repo *store.Repo, pr *store.PullRequest, authorID int64) {
	ctx := context.Background()
	watchers, err := h.store.WatchersOf(ctx, repo.ID, authorID)
	if err != nil {
		return
	}
	url := "/" + repo.OwnerUsername + "/" + repo.Name + "/prs/" + strconv.Itoa(pr.Number)
	summary := pr.AuthorName + " opened PR #" + strconv.Itoa(pr.Number) + ": " + pr.Title
	for _, uid := range watchers {
		h.store.Notify(ctx, uid, &repo.ID, "pr.opened", summary, url)
	}
}

// assignCodeowners reads .forge/CODEOWNERS (or .github/CODEOWNERS) at the source
// branch tip and auto-requests any users whose patterns match the PR's diff paths.
func (h *Handler) assignCodeowners(repo *store.Repo, pr *store.PullRequest) {
	ctx := context.Background()
	cd, err := h.git.Compare(repo.OwnerUsername, repo.Name, pr.TargetBranch, pr.SourceBranch)
	if err != nil {
		return
	}
	paths := []string{}
	for _, f := range cd.Files {
		if f.To != "" {
			paths = append(paths, f.To)
		} else if f.From != "" {
			paths = append(paths, f.From)
		}
	}
	if len(paths) == 0 {
		return
	}
	var ownersText []byte
	for _, p := range []string{".forge/CODEOWNERS", ".github/CODEOWNERS", "CODEOWNERS"} {
		if data, err := h.git.Blob(repo.OwnerUsername, repo.Name, pr.SourceBranch, p); err == nil {
			ownersText = data
			break
		}
	}
	if len(ownersText) == 0 {
		return
	}
	rules := gitsvc.ParseCodeowners(string(ownersText))
	matched := gitsvc.MatchOwners(rules, paths)
	for _, username := range matched {
		u, err := h.store.GetUserByUsername(ctx, username)
		if err != nil {
			continue
		}
		if u.ID == pr.AuthorID {
			continue
		}
		// MarkReviewerAsCodeowner upserts a pr_reviewers row with
		// required_by_codeowners=1. This replaces RequestReviewer here so
		// the merge gate can later honor require_codeowner_review.
		_ = h.store.MarkReviewerAsCodeowner(ctx, pr.ID, u.ID)
		url := "/" + repo.OwnerUsername + "/" + repo.Name + "/prs/" + strconv.Itoa(pr.Number)
		summary := "CODEOWNERS: review requested on PR #" + strconv.Itoa(pr.Number) + ": " + pr.Title
		h.store.Notify(ctx, u.ID, &repo.ID, "review_requested", summary, url)
	}
}

func (h *Handler) handleGetPR(w http.ResponseWriter, r *http.Request) {
	pr, _, ok := h.loadPR(w, r)
	if !ok {
		return
	}
	dto := toPRDTO(pr)
	// Hydrate auto-merge arm if any. Failures are silent — the PR view still
	// renders; the user just doesn't see the arm row.
	if arm, err := h.store.GetAutoMergeArm(r.Context(), pr.ID); err == nil && arm != nil {
		armedBy := ""
		if u, err := h.store.GetUserByID(r.Context(), arm.ByUserID); err == nil && u != nil {
			armedBy = u.Username
		}
		dto.AutoMerge = &autoMergeDTO{
			Style:   arm.Style,
			ArmedBy: armedBy,
			ArmedAt: arm.ArmedAt,
			HeadSHA: arm.HeadSHA,
		}
	}
	writeJSON(w, http.StatusOK, dto)
}

func (h *Handler) handleGetPRDiff(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.loadPR(w, r)
	if !ok {
		return
	}
	cd, err := h.git.Compare(repo.OwnerUsername, repo.Name, pr.TargetBranch, pr.SourceBranch)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, cd)
}

type prCommentDTO struct {
	ID        int64  `json:"id"`
	Author    string `json:"author"`
	Body      string `json:"body"`
	CreatedAt string `json:"created_at"`
}

func (h *Handler) handleListPRComments(w http.ResponseWriter, r *http.Request) {
	pr, _, ok := h.loadPR(w, r)
	if !ok {
		return
	}
	cs, err := h.store.ListPRComments(r.Context(), pr.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]prCommentDTO, 0, len(cs))
	for _, c := range cs {
		out = append(out, prCommentDTO{
			ID: c.ID, Author: c.AuthorName, Body: c.Body,
			CreatedAt: c.CreatedAt.Format("2006-01-02T15:04:05Z"),
		})
	}
	writeJSON(w, http.StatusOK, out)
}

type addCommentReq struct {
	Body string `json:"body"`
}

func (h *Handler) handleAddPRComment(w http.ResponseWriter, r *http.Request) {
	pr, _, ok := h.loadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	var req addCommentReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	c, err := h.store.AddPRComment(r.Context(), pr.ID, u.ID, req.Body)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	if h.notify != nil {
		urlPath := "/" + chi.URLParam(r, "owner") + "/" + chi.URLParam(r, "name") + "/prs/" + strconv.Itoa(pr.Number)
		summary := u.Username + " commented on PR #" + strconv.Itoa(pr.Number) + ": " + truncate(req.Body, 80)
		repoID := pr.RepoID
		go h.notify.NotifyMentions(context.Background(), req.Body, &repoID, "mention", summary, urlPath, u.ID)
	}
	writeJSON(w, http.StatusCreated, prCommentDTO{
		ID: c.ID, Author: c.AuthorName, Body: c.Body,
		CreatedAt: c.CreatedAt.Format("2006-01-02T15:04:05Z"),
	})
}

func truncate(s string, n int) string {
	if len(s) <= n {
		return s
	}
	return s[:n] + "…"
}

type prActionReq struct {
	Action string `json:"action"` // "merge" | "close" | "reopen"
	Style  string `json:"style"`  // "ff" | "squash" | "rebase" — merge only
	Title  string `json:"title"`  // squash commit title (defaults to PR title)
	Body   string `json:"body"`   // squash commit body
}

func (h *Handler) handlePRAction(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.loadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	var req prActionReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	switch req.Action {
	case "merge":
		if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
			writeError(w, http.StatusForbidden, "write access required")
			return
		}
		if pr.State != "open" {
			writeError(w, http.StatusBadRequest, "PR is not open")
			return
		}
		// Merge gate: enforce branch protection. Admins can override (escape
		// hatch for emergencies — every override is recorded in the audit log
		// downstream).
		if !u.IsAdmin {
			if reason, ok := h.checkMergeGate(r.Context(), repo.ID, pr); !ok {
				writeError(w, http.StatusForbidden, "merge blocked: "+reason)
				return
			}
		}
		// Snapshot before so we can fire the same push hook (CI + reindex + activity).
		before, _ := h.git.Snapshot(repo.OwnerUsername, repo.Name)
		style := gitsvc.MergeStyle(req.Style)
		if style == "" {
			style = gitsvc.MergeFFOnly
		}
		title := strings.TrimSpace(req.Title)
		if title == "" {
			title = pr.Title
		}
		body := strings.TrimSpace(req.Body)
		commitMsg := title + "\n\n" + fmt.Sprintf("Merges PR #%d from %s into %s", pr.Number, pr.SourceBranch, pr.TargetBranch)
		if body != "" {
			commitMsg = title + "\n\n" + body
		}
		mergeSHA, err := h.git.Merge(repo.OwnerUsername, repo.Name, pr.SourceBranch, pr.TargetBranch, style, commitMsg, u.Username, u.Email)
		if err != nil {
			if errors.Is(err, gitsvc.ErrNotFastForward) {
				writeError(w, http.StatusConflict, "non-fast-forward; choose squash or rebase")
				return
			}
			writeError(w, http.StatusConflict, err.Error())
			return
		}
		if err := h.store.UpdatePRState(r.Context(), pr.ID, "merged", mergeSHA); err != nil {
			writeError(w, http.StatusInternalServerError, err.Error())
			return
		}
		go h.events.Emit(context.Background(), repo.ID, "pr.merged", map[string]any{
			"pr":           toPRDTO(pr),
			"merge_commit": mergeSHA,
			"repo":         map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
		})
		// Run the push hook for the target branch so CI fires + search re-indexes.
		go func() {
			after, err := h.git.Snapshot(repo.OwnerUsername, repo.Name)
			if err != nil {
				return
			}
			h.runPushHook(context.Background(), repo, before, after, u.Username)
		}()
	case "close":
		if pr.State != "open" {
			writeError(w, http.StatusBadRequest, "PR is not open")
			return
		}
		if err := h.store.UpdatePRState(r.Context(), pr.ID, "closed", ""); err != nil {
			writeError(w, http.StatusInternalServerError, err.Error())
			return
		}
		go h.events.Emit(context.Background(), repo.ID, "pr.closed", map[string]any{
			"pr":   toPRDTO(pr),
			"repo": map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
		})
	case "reopen":
		if pr.State == "merged" {
			writeError(w, http.StatusBadRequest, "merged PR cannot be reopened")
			return
		}
		if err := h.store.UpdatePRState(r.Context(), pr.ID, "open", ""); err != nil {
			writeError(w, http.StatusInternalServerError, err.Error())
			return
		}
	default:
		writeError(w, http.StatusBadRequest, "unknown action")
		return
	}
	out, _ := h.store.GetPRByID(r.Context(), pr.ID)
	writeJSON(w, http.StatusOK, toPRDTO(out))
}

func (h *Handler) loadPR(w http.ResponseWriter, r *http.Request) (*store.PullRequest, *store.Repo, bool) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return nil, nil, false
	}
	num, err := strconv.Atoi(chi.URLParam(r, "number"))
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid number")
		return nil, nil, false
	}
	pr, err := h.store.GetPR(r.Context(), repo.ID, num)
	if err != nil {
		writeError(w, http.StatusNotFound, "PR not found")
		return nil, nil, false
	}
	return pr, repo, true
}
