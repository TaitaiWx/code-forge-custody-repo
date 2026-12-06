package pull

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"time"

	"github.com/fengwenxuan/forged/internal/ci"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

const mergeQueueCheckTimeout = 2 * time.Hour

var errDependencyRescanPending = errors.New("required dependency advisory rescan is pending")

func (h *Handler) StartMergeQueue(ctx context.Context) func() {
	ctx, cancel := context.WithCancel(ctx)
	done := make(chan struct{})
	go func() {
		defer close(done)
		ticker := time.NewTicker(2 * time.Second)
		defer ticker.Stop()
		for {
			if err := h.ProcessMergeQueue(ctx); err != nil && ctx.Err() == nil {
				slog.Warn("merge queue", "err", err)
			}
			select {
			case <-ctx.Done():
				return
			case <-ticker.C:
			}
		}
	}()
	return func() {
		cancel()
		<-done
	}
}

func (h *Handler) ProcessMergeQueue(ctx context.Context) error {
	if h.CI == nil || h.PushJournal == nil {
		return nil
	}
	entries, err := h.Store.MergeQueueWork(ctx)
	if err != nil {
		return err
	}
	var failures []error
	for _, entry := range entries {
		if ctx.Err() != nil {
			return ctx.Err()
		}
		if err := h.processMergeQueueEntry(ctx, entry); err != nil {
			failures = append(failures, fmt.Errorf("entry %d: %w", entry.ID, err))
		}
	}
	return errors.Join(failures...)
}

func (h *Handler) processMergeQueueEntry(ctx context.Context, snapshot *store.MergeQueueEntry) error {
	lock, err := h.Git.TryLockMergeQueue(snapshot.RepoID)
	if err != nil || lock == nil {
		return err
	}
	defer lock.Close()
	ctx, cancel := context.WithTimeout(ctx, 30*time.Second)
	defer cancel()
	entry, err := h.Store.GetMergeQueueEntry(ctx, snapshot.ID)
	if errors.Is(err, store.ErrNotFound) {
		return nil
	}
	if err != nil {
		return err
	}
	if err := h.Store.MarkMergeQueueChecked(ctx, entry.ID, time.Now()); err != nil {
		return err
	}
	repo, err := h.Store.GetRepoByID(ctx, entry.RepoID)
	if err != nil {
		return err
	}
	if entry.Cleanup {
		if !h.Store.IsRepoDeleted(ctx, repo.ID) {
			if err := h.Git.DropMergeCandidate(ctx, repo.OwnerUsername, repo.Name, entry.ID); err != nil {
				return err
			}
		}
		return h.Store.ClearMergeQueueCleanup(ctx, entry.ID)
	}
	if entry.Status != "queued" && entry.Status != "checking" {
		return nil
	}
	return h.advanceMergeQueueEntry(ctx, repo, entry)
}

func (h *Handler) advanceMergeQueueEntry(ctx context.Context, repo *store.Repo, entry *store.MergeQueueEntry) error {
	pr, err := h.Store.GetPRByID(ctx, entry.PRID)
	if err != nil {
		return err
	}
	if pr.State == "merged" && pr.MergeCommit != "" && pr.MergeCommit == entry.CandidateSHA {
		return h.finishMergeQueue(ctx, entry, "merged", "")
	}
	if h.Store.IsRepoDeleted(ctx, repo.ID) {
		return h.finishMergeQueue(ctx, entry, "canceled", "repository was deleted")
	}
	base, err := h.Git.BranchCommit(repo.OwnerUsername, repo.Name, entry.TargetBranch)
	if errors.Is(err, gitsvc.ErrNotFound) {
		return h.finishMergeQueue(ctx, entry, "failed", "target branch no longer exists")
	}
	if err != nil || base == entry.CandidateSHA {
		// If the ref moved to our candidate, the publication journal can
		// finish the PR metadata after a replica dies during publication.
		return err
	}
	setting, err := h.Store.GetMergeQueueSetting(ctx, repo.ID, entry.TargetBranch)
	if err != nil {
		return err
	}
	if setting.Workflow == "" || repo.IsArchived || pr.State != "open" || pr.IsDraft {
		return h.finishMergeQueue(ctx, entry, "canceled", "pull request or target branch is no longer eligible")
	}
	head, fork, err := h.mergeQueueSource(ctx, repo, pr)
	if errors.Is(err, errForkSnapshotStale) || errors.Is(err, errForkSourceGone) {
		return h.finishMergeQueue(ctx, entry, "canceled", err.Error())
	}
	if errors.Is(err, gitsvc.ErrNotFound) || (err == nil && head != entry.HeadSHA) {
		if fork != nil {
			return h.finishMergeQueue(ctx, entry, "canceled", "fork branch changed; review and requeue the new head")
		}
		return h.finishMergeQueue(ctx, entry, "failed", "source branch changed; review and requeue the new head")
	}
	if err != nil {
		return err
	}
	user, err := h.Store.GetUserByID(ctx, entry.QueuedBy)
	if err != nil && !errors.Is(err, store.ErrNotFound) {
		return err
	}
	if user == nil || user.Deleted || !h.Store.CanWrite(ctx, repo, user.ID, user.IsAdmin) {
		return h.finishMergeQueue(ctx, entry, "canceled", "the user who queued this pull request lost write access")
	}
	proposed := ""
	if entry.BaseSHA == base {
		proposed = entry.CandidateSHA
	}
	if reason, ok := h.checkMergeGate(ctx, repo, pr, base, head, proposed, false); !ok {
		return h.finishMergeQueue(ctx, entry, "failed", reason)
	}
	if entry.BaseSHA != base || entry.Workflow != setting.Workflow || entry.CandidateSHA == "" {
		return h.prepareMergeQueueCandidate(ctx, repo, pr, user, entry, base, setting)
	}
	if entry.PipelineID == 0 {
		return h.startMergeQueueChecks(ctx, repo, entry, pr.SourceRepoID != 0)
	}
	pipeline, err := h.Store.GetPipeline(ctx, entry.PipelineID)
	if err != nil {
		return err
	}
	if pipeline.RepoID != repo.ID || pipeline.CommitSHA != entry.CandidateSHA || pipeline.WorkflowSHA != entry.BaseSHA ||
		pipeline.Workflow != entry.Workflow || pipeline.Trigger != ci.MergeQueueTrigger {
		return h.finishMergeQueue(ctx, entry, "failed", "validation pipeline does not match the merge candidate")
	}
	started, err := time.Parse(time.RFC3339Nano, entry.StartedAt)
	if err != nil {
		return err
	}
	deadline := started.Add(mergeQueueCheckTimeout)
	switch pipeline.Status {
	case "success":
		if pipeline.FinishedAt == nil || pipeline.FinishedAt.After(deadline) {
			return h.finishMergeQueue(ctx, entry, "failed", "merge result pipeline timed out")
		}
		if err := h.checkQueuedDependencyGate(ctx, pipeline.ID, setting.DependencyScanJob, deadline); err != nil {
			return h.handleQueueGateError(ctx, entry, err)
		}
		if setting.SASTScanJob != "" {
			reason, err := h.Store.SASTScanGate(ctx, pipeline.ID, setting.SASTScanJob)
			if err != nil {
				return err
			}
			if reason != "" {
				return h.finishMergeQueue(ctx, entry, "failed", reason)
			}
		}
		return h.publishQueuedMerge(ctx, repo, pr, user, entry, fork, setting.DependencyScanJob, deadline)
	case "failure", "canceled":
		return h.finishMergeQueue(ctx, entry, "failed", "merge result pipeline "+pipeline.Status)
	}
	if time.Now().After(deadline) {
		return h.finishMergeQueue(ctx, entry, "failed", "merge result pipeline timed out")
	}
	return nil
}

func (h *Handler) prepareMergeQueueCandidate(ctx context.Context, repo *store.Repo, pr *store.PullRequest, user *store.User, entry *store.MergeQueueEntry, base string, setting store.MergeQueueSetting) error {
	if entry.PipelineID != 0 {
		if err := h.Store.CancelPipeline(ctx, entry.PipelineID); err != nil {
			return err
		}
	}
	validation, err := h.mergeQueueWorkflow(repo, base, setting.Workflow, pr.SourceRepoID != 0)
	if err != nil {
		return h.finishMergeQueue(ctx, entry, "failed", err.Error())
	}
	if _, exists := validation.Jobs[setting.DependencyScanJob]; setting.DependencyScanJob != "" && !exists {
		return h.finishMergeQueue(ctx, entry, "failed", "required dependency scan job was not found in the target workflow")
	}
	if _, exists := validation.Jobs[setting.SASTScanJob]; setting.SASTScanJob != "" && !exists {
		return h.finishMergeQueue(ctx, entry, "failed", "required SAST scan job was not found in the target workflow")
	}
	if base == entry.HeadSHA {
		return h.finishMergeQueue(ctx, entry, "failed", "the source commit is already the target tip")
	}
	at, err := time.Parse(time.RFC3339Nano, entry.CreatedAt)
	if err != nil {
		return err
	}
	message := fmt.Sprintf("Merge PR #%d: %s\n", pr.Number, pr.Title)
	if err := h.CheckWebSecretContent(ctx, repo.ID, user.Username, "", message); err != nil {
		if errors.Is(err, httpx.ErrPushSecretDetected) {
			return h.finishMergeQueue(ctx, entry, "failed", err.Error())
		}
		return err
	}
	sha, err := h.Git.PrepareMergeCandidate(ctx, repo.OwnerUsername, repo.Name, base, entry.HeadSHA, user.Username, user.Email, message, at)
	if errors.Is(err, gitsvc.ErrMergeConflict) {
		return h.finishMergeQueue(ctx, entry, "failed", "source and current target have a merge conflict")
	}
	if err != nil {
		return err
	}
	if err := h.CheckRepoGitStorage(ctx, repo.ID, h.Git.Path(repo.OwnerUsername, repo.Name)); err != nil {
		if errors.Is(err, store.ErrStorageQuotaExceeded) {
			return h.finishMergeQueue(ctx, entry, "failed", err.Error())
		}
		return err
	}
	if err := h.Store.SetMergeQueueCandidate(ctx, entry.ID, base, sha, setting.Workflow); err != nil {
		return err
	}
	entry.BaseSHA, entry.CandidateSHA, entry.Workflow = base, sha, setting.Workflow
	return h.startMergeQueueChecks(ctx, repo, entry, pr.SourceRepoID != 0)
}

func (h *Handler) mergeQueueWorkflow(repo *store.Repo, base, path string, fromFork bool) (*ci.Workflow, error) {
	data, err := h.Git.Blob(repo.OwnerUsername, repo.Name, base, path)
	if err != nil {
		return nil, errors.New("configured validation workflow could not be read on the target branch")
	}
	workflow, err := ci.ParseMergeQueueWorkflow(path, data)
	if err != nil {
		return nil, err
	}
	if fromFork {
		for _, job := range workflow.Jobs {
			if !job.IsSelfHosted() {
				return nil, errors.New("fork merge queue workflows require every job to select a self-hosted runner")
			}
		}
	}
	return workflow, nil
}

func (h *Handler) startMergeQueueChecks(ctx context.Context, repo *store.Repo, entry *store.MergeQueueEntry, fromFork bool) error {
	workflow, err := h.mergeQueueWorkflow(repo, entry.BaseSHA, entry.Workflow, fromFork)
	if err != nil {
		return h.finishMergeQueue(ctx, entry, "failed", err.Error())
	}
	if err := h.Git.PinMergeCandidate(ctx, repo.OwnerUsername, repo.Name, entry.ID, entry.CandidateSHA); err != nil {
		return err
	}
	return h.CI.TriggerMergeQueue(ctx, repo, entry, workflow)
}

func (h *Handler) checkQueuedDependencyGate(ctx context.Context, pipelineID int64, job string, deadline time.Time) error {
	if job == "" {
		return nil
	}
	now := time.Now()
	source := h.DependencyRescanSource()
	if source != "" && !now.Before(deadline) {
		return mergeApprovalError("required dependency advisory rescan timed out")
	}
	reason, waiting, err := h.Store.DependencyScanGate(ctx, pipelineID, job, source, now, h.DependencyRescanInterval)
	if err != nil {
		return err
	}
	if reason != "" {
		return mergeApprovalError(reason)
	}
	if waiting {
		return errDependencyRescanPending
	}
	return nil
}

func (h *Handler) handleQueueGateError(ctx context.Context, entry *store.MergeQueueEntry, err error) error {
	if errors.Is(err, errDependencyRescanPending) {
		return nil
	}
	var blocked mergeApprovalError
	if errors.As(err, &blocked) {
		return h.finishMergeQueue(ctx, entry, "failed", blocked.Error())
	}
	return err
}

func (h *Handler) publishQueuedMerge(ctx context.Context, repo *store.Repo, pr *store.PullRequest, user *store.User,
	entry *store.MergeQueueEntry, fork *gitsvc.ForkBranch, dependencyJob string, deadline time.Time) error {
	payload, err := json.Marshal(toPRDTO(pr))
	if err != nil {
		return err
	}
	publish, eventID := h.RepoPublisher(ctx, repo.ID, user.Username, &gitsvc.RecordedMerge{
		PRID: pr.ID, Auto: true, QueueEntry: entry.ID, Payload: payload,
	}, func(update gitsvc.RefUpdate) error {
		if reason, ok := h.checkMergeGate(ctx, repo, pr, update.Before, entry.HeadSHA, update.After, false); !ok {
			return mergeApprovalError(reason)
		}
		return h.checkQueuedDependencyGate(ctx, entry.PipelineID, dependencyJob, deadline)
	})
	err = h.Git.PublishMergeCandidate(ctx, repo.OwnerUsername, repo.Name, pr.SourceBranch, entry.TargetBranch,
		entry.HeadSHA, entry.BaseSHA, entry.CandidateSHA, fork, publish)
	if errors.Is(err, gitsvc.ErrRefChanged) {
		return nil // Reconcile the current head and target on the next pass.
	}
	if errors.Is(err, store.ErrStorageQuotaExceeded) || errors.Is(err, httpx.ErrPushSecretDetected) ||
		errors.Is(err, httpx.ErrSecretScanUnavailable) {
		return h.finishMergeQueue(ctx, entry, "failed", err.Error())
	}
	if err != nil {
		return h.handleQueueGateError(ctx, entry, err)
	}
	if _, err := h.Store.FinalizeRecordedMerge(ctx, repo.ID, pr.ID, eventID, entry.CandidateSHA, time.Now()); err != nil {
		return err
	}
	return h.finishMergeQueue(ctx, entry, "merged", "")
}

func (h *Handler) finishMergeQueue(ctx context.Context, entry *store.MergeQueueEntry, status, reason string) error {
	if status != "merged" && entry.PipelineID != 0 {
		if err := h.Store.CancelPipeline(ctx, entry.PipelineID); err != nil {
			return err
		}
	}
	return h.Store.FinishMergeQueueEntry(ctx, entry.ID, status, reason)
}
