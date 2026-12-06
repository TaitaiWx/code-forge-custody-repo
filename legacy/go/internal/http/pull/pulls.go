package pull

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

type prDTO struct {
	ID               int64   `json:"id"`
	Number           int     `json:"number"`
	Title            string  `json:"title"`
	Description      string  `json:"description"`
	SourceBranch     string  `json:"source_branch"`
	SourceBranchName string  `json:"source_branch_name,omitempty"`
	TargetBranch     string  `json:"target_branch"`
	State            string  `json:"state"`
	IsDraft          bool    `json:"is_draft"`
	Author           string  `json:"author"`
	MergeCommit      string  `json:"merge_commit,omitempty"`
	CreatedAt        string  `json:"created_at"`
	UpdatedAt        string  `json:"updated_at"`
	ClosedAt         *string `json:"closed_at,omitempty"`

	// Auto-merge (migration 0024). Populated only by GetPR — list
	// endpoints leave this nil to keep payloads small.
	AutoMerge           *autoMergeDTO          `json:"auto_merge,omitempty"`
	MergeQueueRequired  bool                   `json:"merge_queue_required,omitempty"`
	MergeQueueEntry     *store.MergeQueueEntry `json:"merge_queue_entry,omitempty"`
	CanManageMergeQueue bool                   `json:"can_manage_merge_queue,omitempty"`
	CanRefreshFork      bool                   `json:"can_refresh_fork,omitempty"`
	OrgApprovals        *orgApprovalDTO        `json:"organization_approvals,omitempty"`
}

type orgApprovalDTO struct {
	Required int `json:"required"`
	Approved int `json:"approved"`
}

type autoMergeDTO struct {
	Style                string `json:"style"`
	ArmedBy              string `json:"armed_by"`
	ArmedAt              string `json:"armed_at"`
	HeadSHA              string `json:"head_sha"`
	RequiresConfirmation bool   `json:"requires_confirmation"`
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
	if p.SourceRepoID != 0 {
		d.SourceBranchName, _ = gitsvc.ForkSnapshotBranch(p.SourceBranch, p.SourceRepoID)
	}
	return d
}

func (h *Handler) ListPRs(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	state := r.URL.Query().Get("state")
	if state == "" {
		state = "open"
	}
	prs, err := h.Store.ListPRs(r.Context(), repo.ID, state)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]prDTO, 0, len(prs))
	for _, p := range prs {
		out = append(out, toPRDTO(p))
	}
	httpx.WriteJSON(w, http.StatusOK, out)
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

func (h *Handler) CreatePR(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	var req createPRReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	req.normalize()
	if strings.HasPrefix(req.SourceBranch, "refs/forks/") {
		httpx.WriteError(w, http.StatusBadRequest, "use the cross-fork pull request endpoint for a fork source")
		return
	}
	if req.TargetBranch == "" {
		req.TargetBranch = repo.DefaultBranch
	}
	// Validate both branches exist.
	if _, err := h.Git.Compare(repo.OwnerUsername, repo.Name, req.TargetBranch, req.SourceBranch); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "branch error: "+err.Error())
		return
	}
	pr, err := h.Store.CreatePR(r.Context(), repo.ID, u.ID, req.Title, req.Description, req.SourceBranch, req.TargetBranch)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	go h.Events.Emit(context.Background(), repo.ID, "pr.opened", map[string]any{
		"pr":   toPRDTO(pr),
		"repo": map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
	})
	h.Store.RecordActivity(r.Context(), repo.ID, u.ID, "pr.opened", map[string]any{
		"pr": toPRDTO(pr), "repo": map[string]any{"owner": repo.OwnerUsername, "name": repo.Name},
	})
	if h.CI != nil && h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		h.TriggerPullRequestCI(r.Context(), repo, pr.SourceBranch, pr.TargetBranch, "", "opened")
	}
	// Notify watchers + auto-request CODEOWNERS-matched reviewers (best-effort).
	go h.notifyPROpened(repo, pr, u.ID)
	go h.assignCodeowners(repo, pr)
	// AI auto-review (opt-in, default off). Runs in background — failures are
	// silent so a misconfigured AI never blocks PR open.
	go h.maybeAutoAIReview(repo, pr, u)
	httpx.WriteJSON(w, http.StatusCreated, toPRDTO(pr))
}

// notifyPROpened notifies repo watchers (excluding the author) of a new PR.
func (h *Handler) notifyPROpened(repo *store.Repo, pr *store.PullRequest, authorID int64) {
	ctx := context.Background()
	watchers, err := h.Store.WatchersOf(ctx, repo.ID, authorID)
	if err != nil {
		return
	}
	url := "/" + repo.OwnerUsername + "/" + repo.Name + "/prs/" + strconv.Itoa(pr.Number)
	summary := pr.AuthorName + " opened PR #" + strconv.Itoa(pr.Number) + ": " + pr.Title
	for _, uid := range watchers {
		h.Store.Notify(ctx, uid, &repo.ID, "pr.opened", summary, url)
	}
}

func (h *Handler) GetPR(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	dto := toPRDTO(pr)
	uid, isAdmin := httpx.UIDFromAuth(r)
	if repo.OrgID != nil && pr.State == "open" {
		if minimum, err := h.OrganizationApprovalMinimum(r.Context(), repo, pr.TargetBranch); err == nil && minimum > 0 {
			if head := h.reviewHead(repo, pr); head != "" {
				if count, err := h.Store.GroupApprovalCount(r.Context(), repo.ID, pr.ID, head); err == nil {
					dto.OrgApprovals = &orgApprovalDTO{Required: minimum, Approved: count}
				}
			}
		}
	}
	if uid != 0 && pr.SourceRepoID != 0 && pr.State == "open" && !repo.IsArchived {
		if source, _, err := h.forkSource(r.Context(), repo, pr); err == nil {
			dto.CanRefreshFork = h.Store.CanWrite(r.Context(), source, uid, isAdmin)
		}
		w.Header().Set("Cache-Control", "private, no-store")
	}
	if workflow, err := h.Store.MergeQueueWorkflow(r.Context(), pr.RepoID, pr.TargetBranch); err == nil {
		dto.MergeQueueRequired = workflow != ""
	}
	if entry, err := h.Store.LatestMergeQueueEntry(r.Context(), pr.ID); err == nil {
		dto.MergeQueueEntry = entry
	}
	if dto.MergeQueueRequired || dto.MergeQueueEntry != nil {
		dto.CanManageMergeQueue = uid != 0 && !repo.IsArchived && h.Store.CanWrite(r.Context(), repo, uid, isAdmin)
		w.Header().Set("Cache-Control", "private, no-store")
	}
	// Hydrate auto-merge arm if any. Failures are silent — the PR view still
	// renders; the user just doesn't see the arm row.
	if arm, err := h.Store.GetAutoMergeArm(r.Context(), pr.ID); err == nil && arm != nil {
		armedBy := ""
		if u, err := h.Store.GetUserByID(r.Context(), arm.ByUserID); err == nil && u != nil {
			armedBy = u.Username
		}
		style := arm.Style
		if style == "" {
			style = "ff"
		}
		dto.AutoMerge = &autoMergeDTO{
			Style:                style,
			ArmedBy:              armedBy,
			ArmedAt:              arm.ArmedAt,
			HeadSHA:              arm.HeadSHA,
			RequiresConfirmation: arm.HeadSHA == "",
		}
	}
	httpx.WriteJSON(w, http.StatusOK, dto)
}

func (h *Handler) GetPRDiff(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	cd, err := h.Git.Compare(repo.OwnerUsername, repo.Name, pr.TargetBranch, pr.SourceBranch)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, cd)
}

func (h *Handler) ListPRComments(w http.ResponseWriter, r *http.Request) {
	pr, _, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	cs, err := h.Store.ListPRComments(r.Context(), pr.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]httpx.PRCommentDTO, 0, len(cs))
	for _, c := range cs {
		out = append(out, httpx.PRCommentDTO{
			ID: c.ID, Author: c.AuthorName, Body: c.Body,
			CreatedAt: c.CreatedAt.Format("2006-01-02T15:04:05Z"),
		})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) AddPRComment(w http.ResponseWriter, r *http.Request) {
	pr, _, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	var req httpx.AddCommentReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	c, err := h.Store.AddPRComment(r.Context(), pr.ID, u.ID, req.Body)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	if h.Notify != nil {
		urlPath := "/" + chi.URLParam(r, "owner") + "/" + chi.URLParam(r, "name") + "/prs/" + strconv.Itoa(pr.Number)
		summary := u.Username + " commented on PR #" + strconv.Itoa(pr.Number) + ": " + httpx.Truncate(req.Body, 80)
		repoID := pr.RepoID
		go h.Notify.NotifyMentions(context.Background(), req.Body, &repoID, "mention", summary, urlPath, u.ID)
	}
	httpx.WriteJSON(w, http.StatusCreated, httpx.PRCommentDTO{
		ID: c.ID, Author: c.AuthorName, Body: c.Body,
		CreatedAt: c.CreatedAt.Format("2006-01-02T15:04:05Z"),
	})
}

type prActionReq struct {
	Action string `json:"action"` // "merge" | "close" | "reopen"
	Style  string `json:"style"`  // "ff" | "squash" | "rebase" — merge only
	Title  string `json:"title"`  // squash commit title (defaults to PR title)
	Body   string `json:"body"`   // squash commit body
}

func (h *Handler) PRAction(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	var req prActionReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.Action == "merge" || req.Action == "close" || req.Action == "reopen" {
		lock := h.waitForPullRequestLock(w, r, repo.ID)
		if lock == nil {
			return
		}
		defer lock.Close()
		current, err := h.Store.GetPRByID(r.Context(), pr.ID)
		if err != nil {
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not reload pull request")
			return
		}
		pr = current
		if req.Action != "merge" && u.ID != pr.AuthorID && !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
			httpx.WriteError(w, http.StatusForbidden, "only the author or a maintainer can change pull request state")
			return
		}
	}
	switch req.Action {
	case "merge":
		if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
			httpx.WriteError(w, http.StatusForbidden, "write access required")
			return
		}
		if !h.AllowDirectBranchUpdate(w, r, repo.ID, pr.TargetBranch) {
			return
		}
		if pr.State != "open" {
			httpx.WriteError(w, http.StatusBadRequest, "PR is not open")
			return
		}
		var before map[string]string
		if h.PushJournal == nil {
			before, _ = h.Git.Snapshot(repo.OwnerUsername, repo.Name)
		}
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
		mergeSHA, eventID, err := h.mergeWithJournal(r.Context(), repo, pr, u, style, commitMsg, false, "")
		if err != nil {
			if httpx.WriteStorageError(w, err) || httpx.WriteSecretProtectionError(w, err) {
				return
			}
			if errors.Is(err, gitsvc.ErrNotFastForward) {
				httpx.WriteError(w, http.StatusConflict, "non-fast-forward; choose squash or rebase")
				return
			}
			if errors.Is(err, gitsvc.ErrPushJournalUnavailable) {
				httpx.WriteError(w, http.StatusServiceUnavailable, gitsvc.ErrPushJournalUnavailable.Error())
				return
			}
			var blocked mergeApprovalError
			if errors.As(err, &blocked) {
				httpx.WriteError(w, http.StatusForbidden, blocked.Error())
				return
			}
			httpx.WriteError(w, http.StatusConflict, err.Error())
			return
		}
		if eventID != "" {
			if _, err := h.Store.FinalizeRecordedMerge(r.Context(), repo.ID, pr.ID, eventID, mergeSHA, time.Now()); err != nil {
				httpx.WriteError(w, http.StatusInternalServerError, "merge committed in Git, PR update pending")
				return
			}
			break
		}
		if err := h.Store.UpdatePRState(r.Context(), pr.ID, "merged", mergeSHA); err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, err.Error())
			return
		}
		go h.Events.Emit(context.Background(), repo.ID, "pr.merged", map[string]any{
			"pr":           toPRDTO(pr),
			"merge_commit": mergeSHA,
			"repo":         map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
		})
		// Run the push hook for the target branch so CI fires + search re-indexes.
		go func() {
			after, err := h.Git.Snapshot(repo.OwnerUsername, repo.Name)
			if err != nil {
				return
			}
			h.RunPushHook(context.Background(), repo, before, after, u.Username)
		}()
	case "close":
		if pr.State != "open" {
			httpx.WriteError(w, http.StatusBadRequest, "PR is not open")
			return
		}
		if err := h.Store.UpdatePRState(r.Context(), pr.ID, "closed", ""); err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, err.Error())
			return
		}
		go h.Events.Emit(context.Background(), repo.ID, "pr.closed", map[string]any{
			"pr":   toPRDTO(pr),
			"repo": map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
		})
	case "reopen":
		if pr.State == "merged" {
			httpx.WriteError(w, http.StatusBadRequest, "merged PR cannot be reopened")
			return
		}
		if err := h.Store.UpdatePRState(r.Context(), pr.ID, "open", ""); err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, err.Error())
			return
		}
		if h.CI != nil && h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
			h.TriggerPullRequestCI(r.Context(), repo, pr.SourceBranch, pr.TargetBranch, "", "reopened")
		}
	default:
		httpx.WriteError(w, http.StatusBadRequest, "unknown action")
		return
	}
	out, _ := h.Store.GetPRByID(r.Context(), pr.ID)
	httpx.WriteJSON(w, http.StatusOK, toPRDTO(out))
}

type mergeApprovalError string

func (e mergeApprovalError) Error() string { return "merge blocked: " + string(e) }

func (h *Handler) mergeWithJournal(ctx context.Context, repo *store.Repo, pr *store.PullRequest, user *store.User,
	style gitsvc.MergeStyle, message string, auto bool, expectedHead string) (string, string, error) {
	if err := h.CheckMergeQueueRequired(ctx, repo.ID, pr.TargetBranch); err != nil {
		return "", "", err
	}
	var fork *gitsvc.ForkBranch
	if pr.SourceRepoID != 0 {
		head, source, err := h.mergeQueueSource(ctx, repo, pr)
		if err != nil {
			return "", "", err
		}
		if expectedHead != "" && expectedHead != head {
			return "", "", gitsvc.ErrRefChanged
		}
		expectedHead, fork = head, source
	}
	if style == gitsvc.MergeSquash {
		if err := h.CheckWebSecretContent(ctx, repo.ID, user.Username, "", message); err != nil {
			return "", "", err
		}
	}
	merge := &gitsvc.RecordedMerge{PRID: pr.ID, Auto: auto}
	if h.PushJournal != nil {
		payload, err := json.Marshal(toPRDTO(pr))
		if err != nil {
			return "", "", err
		}
		merge.Payload = payload
	}
	verify := func(base, head, result string) error {
		if expectedHead != "" && head != expectedHead {
			return gitsvc.ErrRefChanged
		}
		if reason, ok := h.checkMergeGate(ctx, repo, pr, base, head, result, user.IsAdmin); !ok {
			return mergeApprovalError(reason)
		}
		return nil
	}
	var pinnedHead string
	publish, eventID := h.RepoPublisher(ctx, repo.ID, user.Username, merge, func(update gitsvc.RefUpdate) error {
		return verify(update.Before, pinnedHead, update.After)
	})
	if fork != nil {
		publish = h.Git.GuardForkPublication(ctx, pr.SourceBranch, expectedHead, fork, publish)
	}
	check := func(_, head, _ string) error {
		pinnedHead = head
		return nil
	}
	sha, err := h.Git.MergeChecked(repo.OwnerUsername, repo.Name, pr.SourceBranch, pr.TargetBranch, style, message,
		user.Username, user.Email, check, publish)
	return sha, eventID, err
}
