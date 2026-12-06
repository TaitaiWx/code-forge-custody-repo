package repo

import (
	"context"
	"errors"
	"log/slog"
	"net/http"
	"os"
	"strconv"
	"time"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/secretscan"
	"github.com/fengwenxuan/forged/internal/store"
)

const secretHistoryPageSize = 50

type historyReport struct {
	store.SecretHistoryScan
	Complete  bool                 `json:"complete"`
	Cleanup   bool                 `json:"cleanup_pending"`
	Findings  []secretscan.Finding `json:"findings"`
	NextAfter string               `json:"next_after,omitempty"`
}

func (h *Handler) queueSecretHistory(w http.ResponseWriter, r *http.Request, repo *store.Repo) {
	location, current := h.lockSettingsRepoLocation(w, r, repo, false)
	if location == nil {
		return
	}
	defer location.Close()
	repo = current
	actor := auth.FromContext(r.Context())
	scan, created, err := h.Store.QueueSecretHistory(r.Context(), repo.ID, actor.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not queue historical secret scan")
		return
	}
	if created {
		h.Audit(r, "repo.secret_history.queue", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
			map[string]any{"generation": scan.Generation})
	}
	status := http.StatusAccepted
	if !scan.Active() {
		status = http.StatusOK
	}
	h.writeHistoryReport(w, r, repo.ID, "", "", status)
}

func (h *Handler) GetSecretHistory(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.secretProtectionAdmin(w, r)
	if !ok {
		return
	}
	after := r.URL.Query().Get("after")
	generation := r.URL.Query().Get("generation")
	if after != "" && (!secretscan.ObjectID(after) || generation == "") {
		httpx.WriteError(w, http.StatusBadRequest, "a valid scan generation and object cursor are required")
		return
	}
	location, current := h.lockSettingsRepoLocation(w, r, repo, false)
	if location == nil {
		return
	}
	defer location.Close()
	h.writeHistoryReport(w, r, current.ID, generation, after, http.StatusOK)
}

func (h *Handler) writeHistoryReport(w http.ResponseWriter, r *http.Request, repoID int64, generation, after string, status int) {
	scan, findings, err := h.Store.SecretHistoryReport(r.Context(), repoID, after, secretHistoryPageSize+1)
	if errors.Is(err, store.ErrNotFound) {
		w.Header().Set("Cache-Control", "private, no-store")
		httpx.WriteJSON(w, http.StatusOK, nil)
		return
	}
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not load historical secret scan")
		return
	}
	if generation != "" && generation != strconv.FormatInt(scan.Generation, 10) {
		httpx.WriteError(w, http.StatusConflict, "historical secret scan has changed")
		return
	}
	if after != "" && scan.Active() {
		httpx.WriteError(w, http.StatusConflict, "historical secret scan is still in progress")
		return
	}
	report := historyReport{SecretHistoryScan: scan, Complete: scan.Status == "complete", Cleanup: scan.Cleanup, Findings: findings}
	if len(findings) > secretHistoryPageSize {
		report.Findings = findings[:secretHistoryPageSize]
		report.NextAfter = report.Findings[len(report.Findings)-1].Object
	}
	w.Header().Set("Cache-Control", "private, no-store")
	httpx.WriteJSON(w, status, report)
}

func (h *Handler) StartSecretHistory(ctx context.Context) func() {
	ctx, cancel := context.WithCancel(ctx)
	done := make(chan struct{})
	go func() {
		defer close(done)
		ticker := time.NewTicker(time.Second)
		defer ticker.Stop()
		for {
			if err := h.ProcessSecretHistory(ctx); err != nil && ctx.Err() == nil {
				slog.Warn("secret history worker", "err", err)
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

func (h *Handler) ProcessSecretHistory(ctx context.Context) error {
	ids, err := h.Store.SecretHistoryWork(ctx)
	if err != nil {
		return err
	}
	var failures []error
	for _, id := range ids {
		if ctx.Err() != nil {
			return ctx.Err()
		}
		if err := h.processSecretHistory(ctx, id); err != nil {
			failures = append(failures, err)
		}
	}
	return errors.Join(failures...)
}

func (h *Handler) processSecretHistory(ctx context.Context, repoID int64) error {
	lock, err := h.Git.TryLockSecretHistory(repoID)
	if err != nil {
		return errors.Join(err, h.Store.DelaySecretHistory(ctx, repoID, 30*time.Second))
	}
	if lock == nil {
		return h.Store.DelaySecretHistory(ctx, repoID, 2*time.Second)
	}
	defer lock.Close()
	lockCtx, cancel := context.WithTimeout(ctx, time.Second)
	location, err := h.Git.LockRepositoryLocation(lockCtx, repoID, false)
	cancel()
	if errors.Is(err, context.DeadlineExceeded) {
		return h.Store.DelaySecretHistory(ctx, repoID, 2*time.Second)
	}
	if err != nil {
		return err
	}
	defer location.Close()
	scan, err := h.Store.GetSecretHistory(ctx, repoID)
	if errors.Is(err, store.ErrNotFound) {
		return nil
	}
	if err != nil || (!scan.Active() && !scan.Cleanup) {
		return err
	}
	repo, err := h.Store.GetRepoByID(ctx, repoID)
	if errors.Is(err, store.ErrNotFound) {
		return nil
	}
	if err != nil {
		return err
	}
	path := h.Git.Path(repo.OwnerUsername, repo.Name)
	if scan.Cleanup {
		return h.cleanupSecretHistory(ctx, path, scan)
	}
	if _, err := h.Store.GetActiveRepoByID(ctx, repoID); errors.Is(err, store.ErrNotFound) {
		return h.finishSecretHistory(ctx, path, scan, "canceled", "repository_deleted")
	} else if err != nil {
		return err
	}

	if scan.Status == "queued" {
		snapshotCtx, cancel := context.WithTimeout(ctx, 5*time.Minute)
		snapshot, err := secretscan.PrepareHistory(snapshotCtx, path, scan.Generation)
		cancel()
		if err != nil {
			if ctx.Err() != nil {
				return ctx.Err()
			}
			return h.finishSecretHistory(ctx, path, scan, "failed", "unavailable")
		}
		return h.Store.StartSecretHistory(ctx, scan, snapshot)
	}

	batchCtx, cancel := context.WithTimeout(ctx, 45*time.Second)
	batch, err := secretscan.ScanHistoryBatch(batchCtx, path, scan.Generation, scan.Checked)
	cancel()
	if err != nil || batch.Total != scan.TotalObjects {
		if ctx.Err() != nil {
			return ctx.Err()
		}
		return h.finishSecretHistory(ctx, path, scan, "failed", "unavailable")
	}
	done, err := h.Store.CheckpointSecretHistory(ctx, scan, batch)
	if err != nil || !done {
		return err
	}
	return h.reportAndClearSecretHistory(ctx, path, scan)
}

func (h *Handler) finishSecretHistory(ctx context.Context, path string, scan store.SecretHistoryScan, status, reason string) error {
	if err := h.Store.FinishSecretHistory(ctx, scan, status, reason); err != nil {
		return err
	}
	return h.reportAndClearSecretHistory(ctx, path, scan)
}

func (h *Handler) reportAndClearSecretHistory(ctx context.Context, path string, scan store.SecretHistoryScan) error {
	current, findings, err := h.Store.SecretHistoryReport(ctx, scan.RepoID, "", 20)
	if err != nil {
		return err
	}
	h.AuditSecretHistory(ctx, current, findings)
	return h.cleanupSecretHistory(ctx, path, current)
}

func (h *Handler) cleanupSecretHistory(ctx context.Context, path string, scan store.SecretHistoryScan) error {
	cleanupCtx, cancel := context.WithTimeout(ctx, 15*time.Second)
	defer cancel()
	if err := secretscan.ClearHistory(cleanupCtx, path); err != nil && !errors.Is(err, os.ErrNotExist) {
		return errors.Join(err, h.Store.DelaySecretHistory(ctx, scan.RepoID, 30*time.Second))
	}
	return h.Store.ClearSecretHistoryCleanup(ctx, scan)
}
