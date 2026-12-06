package pull

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"os"
	"strings"
	"time"

	"github.com/go-git/go-git/v5/plumbing"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

func (h *Handler) MergeQueue(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	w.Header().Set("Cache-Control", "private, no-store")
	if branch := r.URL.Query().Get("branch"); branch != "" {
		entries, err := h.Store.ListMergeQueue(r.Context(), repo.ID, branch)
		if err != nil {
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not read merge queue")
			return
		}
		httpx.WriteJSON(w, http.StatusOK, entries)
		return
	}
	settings, err := h.Store.ListMergeQueueSettings(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not read merge queue settings")
		return
	}
	httpx.WriteJSON(w, http.StatusOK, settings)
}

func (h *Handler) ConfigureMergeQueue(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	ctx := r.Context()
	u := auth.FromContext(ctx)
	if !h.Store.CanAdminRepoCtx(ctx, repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "repository administrator required")
		return
	}
	var req struct {
		Branch            string  `json:"branch"`
		Workflow          string  `json:"workflow"`
		DependencyScanJob *string `json:"dependency_scan_job"`
		SASTScanJob       *string `json:"sast_scan_job"`
	}
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 8192)).Decode(&req); err != nil ||
		req.Branch == "" || plumbing.NewBranchReferenceName(req.Branch).Validate() != nil {
		httpx.WriteError(w, http.StatusBadRequest, "a valid target branch is required")
		return
	}
	lock := h.lockMergeQueue(w, repo.ID)
	if lock == nil {
		return
	}
	defer lock.Close()
	setting := store.MergeQueueSetting{Branch: req.Branch, Workflow: req.Workflow}
	if req.Workflow != "" && (req.DependencyScanJob == nil || req.SASTScanJob == nil) {
		current, err := h.Store.GetMergeQueueSetting(ctx, repo.ID, req.Branch)
		if err != nil {
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not load merge queue settings")
			return
		}
		setting.DependencyScanJob = current.DependencyScanJob
		setting.SASTScanJob = current.SASTScanJob
	}
	if req.DependencyScanJob != nil {
		setting.DependencyScanJob = strings.TrimSpace(*req.DependencyScanJob)
	}
	if req.SASTScanJob != nil {
		setting.SASTScanJob = strings.TrimSpace(*req.SASTScanJob)
	}
	if setting.DependencyScanJob != "" && (setting.Workflow == "" || len(setting.DependencyScanJob) > 128) {
		httpx.WriteError(w, http.StatusBadRequest, "a required dependency scan job must belong to the validation workflow")
		return
	}
	if setting.SASTScanJob != "" && (setting.Workflow == "" || len(setting.SASTScanJob) > 128) {
		httpx.WriteError(w, http.StatusBadRequest, "a required SAST scan job must belong to the validation workflow")
		return
	}
	if setting.Workflow != "" {
		if h.CI == nil || h.PushJournal == nil || repo.IsArchived {
			httpx.WriteError(w, http.StatusConflict, "merge queue requires an active repository, CI and the Git journal")
			return
		}
		sha, err := h.Git.BranchCommit(repo.OwnerUsername, repo.Name, setting.Branch)
		if err != nil {
			httpx.WriteError(w, http.StatusBadRequest, "target branch does not exist")
			return
		}
		validation, err := h.mergeQueueWorkflow(repo, sha, setting.Workflow, false)
		if err != nil {
			httpx.WriteError(w, http.StatusBadRequest, err.Error())
			return
		}
		if _, exists := validation.Jobs[setting.DependencyScanJob]; setting.DependencyScanJob != "" && !exists {
			httpx.WriteError(w, http.StatusBadRequest, "required dependency scan job was not found in the target workflow")
			return
		}
		if _, exists := validation.Jobs[setting.SASTScanJob]; setting.SASTScanJob != "" && !exists {
			httpx.WriteError(w, http.StatusBadRequest, "required SAST scan job was not found in the target workflow")
			return
		}
		if err := h.Git.CheckMergeQueueSupport(ctx, repo.OwnerUsername, repo.Name, sha); err != nil {
			httpx.WriteError(w, http.StatusServiceUnavailable, "Git must support merge-tree --write-tree to enable the queue")
			return
		}
	}
	if err := h.Store.SetMergeQueue(ctx, repo.ID, setting); err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not update merge queue settings")
		return
	}
	h.Audit(r, "merge_queue.configure", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"branch": setting.Branch, "workflow": setting.Workflow,
			"dependency_scan_job": setting.DependencyScanJob, "sast_scan_job": setting.SASTScanJob})
	httpx.WriteJSON(w, http.StatusOK, setting)
}

func (h *Handler) QueuePullRequest(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	ctx := r.Context()
	u := auth.FromContext(ctx)
	if !h.Store.CanWrite(ctx, repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	lock := h.lockMergeQueue(w, repo.ID)
	if lock == nil {
		return
	}
	defer lock.Close()
	workflow, err := h.Store.MergeQueueWorkflow(ctx, repo.ID, pr.TargetBranch)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not read merge queue settings")
		return
	}
	current, err := h.Store.GetPRByID(ctx, pr.ID)
	if err != nil || current.State != "open" || current.IsDraft || repo.IsArchived || workflow == "" {
		httpx.WriteError(w, http.StatusConflict, "an open, ready pull request with a configured merge queue is required")
		return
	}
	if current.SourceBranch == current.TargetBranch {
		httpx.WriteError(w, http.StatusConflict, "the queue requires a separate source branch")
		return
	}
	head, fork, err := h.mergeQueueSource(ctx, repo, current)
	if err != nil {
		switch {
		case errors.Is(err, errForkSnapshotStale), errors.Is(err, errForkSourceGone):
			httpx.WriteError(w, http.StatusConflict, err.Error())
		case errors.Is(err, gitsvc.ErrNotFound):
			httpx.WriteError(w, http.StatusConflict, "source branch does not exist")
		default:
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not check the source branch")
		}
		return
	}
	base, err := h.Git.BranchCommit(repo.OwnerUsername, repo.Name, current.TargetBranch)
	if err != nil {
		httpx.WriteError(w, http.StatusConflict, "target branch does not exist")
		return
	}
	if fork != nil {
		if _, err := h.mergeQueueWorkflow(repo, base, workflow, true); err != nil {
			httpx.WriteError(w, http.StatusConflict, err.Error())
			return
		}
	}
	if reason, ok := h.checkMergeGate(ctx, repo, current, base, head, "", false); !ok {
		httpx.WriteError(w, http.StatusForbidden, "merge blocked: "+reason)
		return
	}
	if fork != nil {
		previous, err := h.Store.LatestMergeQueueEntry(ctx, current.ID)
		if err == nil && (previous.Status == "queued" || previous.Status == "checking") && previous.HeadSHA != head {
			err = h.finishMergeQueue(ctx, previous, "canceled", "fork branch changed; replaced by the reviewed head")
		}
		if err != nil && !errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not replace the previous merge queue entry")
			return
		}
	}
	entry, err := h.Store.EnqueueMerge(ctx, current, u.ID, head)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not queue pull request")
		return
	}
	h.Audit(r, "merge_queue.enqueue", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"pull_request": current.Number, "entry": entry.ID, "head_sha": entry.HeadSHA})
	httpx.WriteJSON(w, http.StatusAccepted, entry)
}

func (h *Handler) mergeQueueSource(ctx context.Context, repo *store.Repo, pr *store.PullRequest) (string, *gitsvc.ForkBranch, error) {
	if pr.SourceRepoID == 0 && !strings.HasPrefix(pr.SourceBranch, "refs/forks/") {
		head, err := h.Git.BranchCommit(repo.OwnerUsername, repo.Name, pr.SourceBranch)
		return head, nil, err
	}
	source, branch, err := h.forkSource(ctx, repo, pr)
	if err != nil {
		return "", nil, err
	}
	head, err := h.Git.BranchCommit(source.OwnerUsername, source.Name, branch)
	if errors.Is(err, gitsvc.ErrNotFound) {
		return "", nil, errForkSourceGone
	}
	if err != nil {
		return "", nil, err
	}
	if head != h.reviewHead(repo, pr) {
		return "", nil, errForkSnapshotStale
	}
	fork := &gitsvc.ForkBranch{Owner: source.OwnerUsername, Repo: source.Name, Branch: branch}
	fork.GuardPublication = func(ctx context.Context, publish func() error) error {
		err := h.Store.WithActiveRepo(ctx, source.ID, fork.Owner, fork.Repo, publish)
		if errors.Is(err, store.ErrNotFound) {
			return gitsvc.ErrRefChanged
		}
		return err
	}
	return head, fork, nil
}

func (h *Handler) RemoveQueuedPullRequest(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	ctx := r.Context()
	u := auth.FromContext(ctx)
	if !h.Store.CanWrite(ctx, repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	lock := h.lockMergeQueue(w, repo.ID)
	if lock == nil {
		return
	}
	defer lock.Close()
	entry, err := h.Store.LatestMergeQueueEntry(ctx, pr.ID)
	if errors.Is(err, store.ErrNotFound) {
		w.WriteHeader(http.StatusNoContent)
		return
	}
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not read queue entry")
		return
	}
	if entry.Status == "queued" || entry.Status == "checking" {
		if entry.CandidateSHA != "" {
			base, err := h.Git.BranchCommit(repo.OwnerUsername, repo.Name, entry.TargetBranch)
			if err == nil && base == entry.CandidateSHA {
				httpx.WriteError(w, http.StatusConflict, "this merge has already been published")
				return
			}
		}
		if err := h.finishMergeQueue(ctx, entry, "canceled", "removed by "+u.Username); err != nil {
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not remove queue entry")
			return
		}
		h.Audit(r, "merge_queue.remove", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
			map[string]any{"pull_request": pr.Number, "entry": entry.ID})
	}
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) lockMergeQueue(w http.ResponseWriter, repoID int64) *os.File {
	lock, err := h.Git.TryLockMergeQueue(repoID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not lock merge queue")
		return nil
	}
	if lock == nil {
		writeMergeQueueBusy(w)
	}
	return lock
}

func (h *Handler) waitForPullRequestLock(w http.ResponseWriter, r *http.Request, repoID int64) *os.File {
	ctx, cancel := context.WithTimeout(r.Context(), 5*time.Second)
	defer cancel()
	lock, err := h.Git.LockMergeQueue(ctx, repoID)
	switch {
	case r.Context().Err() != nil:
		if lock != nil {
			_ = lock.Close()
		}
	case err == nil:
		return lock
	case errors.Is(err, context.DeadlineExceeded):
		writeMergeQueueBusy(w)
	default:
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not lock merge queue")
	}
	return nil
}

func writeMergeQueueBusy(w http.ResponseWriter) {
	w.Header().Set("Retry-After", "1")
	httpx.WriteError(w, http.StatusConflict, "merge queue is processing this repository; retry shortly")
}
