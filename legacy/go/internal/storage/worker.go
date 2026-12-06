// Package storage runs background housekeeping: integrity scrubs, orphan
// blob GC, CI log + artifact pruning, trash hard-delete, and post-push
// git-fsck. One goroutine, one ticker, all jobs share a transactional
// `storage_jobs` history row so the admin can see "last successful run"
// for everything.
package storage

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/fengwenxuan/forged/internal/backup"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/metrics"
	"github.com/fengwenxuan/forged/internal/objectstore"
	"github.com/fengwenxuan/forged/internal/registry"
	"github.com/fengwenxuan/forged/internal/store"
)

// Config controls the housekeeping cadence + retention. Zero values use
// production-friendly defaults.
type Config struct {
	TickInterval       time.Duration // how often the worker wakes (default 1h)
	ScrubEvery         time.Duration // run scrubber once per (default 7d)
	ScrubBytesPerRun   int64         // cap per-run work (default 5 GiB)
	OrphanGCEvery      time.Duration // (default 6h)
	LogRetainDays      int           // CI job log retention (default 30)
	ArtifactRetainDays int           // CI artifact retention (default 30)
	CacheRetainDays    int           // unused CI cache retention (default 7)
	ArtifactsDir       string        // runtime CI artifact storage root
	DataDir            string        // root of local CI cache locations
	ReleaseAssetsDir   string
	ObjectStorage      objectstore.Store
	TrashRetainDays    int      // soft-delete grace period (default 30)
	BackupTargets      []string // "rsync:user@host:/path" or "s3:bucket/prefix"
}

func (c *Config) defaults() {
	if c.TickInterval == 0 {
		c.TickInterval = time.Hour
	}
	if c.ScrubEvery == 0 {
		c.ScrubEvery = 7 * 24 * time.Hour
	}
	if c.ScrubBytesPerRun == 0 {
		c.ScrubBytesPerRun = 5 << 30 // 5 GiB
	}
	if c.OrphanGCEvery == 0 {
		c.OrphanGCEvery = 6 * time.Hour
	}
	if c.LogRetainDays == 0 {
		c.LogRetainDays = 30
	}
	if c.ArtifactRetainDays == 0 {
		c.ArtifactRetainDays = 30
	}
	if c.CacheRetainDays <= 0 {
		c.CacheRetainDays = 7
	}
	if c.TrashRetainDays == 0 {
		c.TrashRetainDays = 30
	}
}

type Worker struct {
	cfg       Config
	st        *store.Store
	bs        *registry.BlobStore
	git       *gitsvc.Service
	reposDir  string
	backupDir string

	stop chan struct{}
	wg   sync.WaitGroup

	// fsck inbox: receives repo IDs from the push hook for async fsck.
	fsckCh chan int64
}

func New(cfg Config, st *store.Store, bs *registry.BlobStore, git *gitsvc.Service, reposDir, backupDir string) *Worker {
	cfg.defaults()
	if cfg.ArtifactsDir == "" {
		cfg.ArtifactsDir = filepath.Join(filepath.Dir(reposDir), "artifacts")
	}
	if cfg.ReleaseAssetsDir == "" {
		cfg.ReleaseAssetsDir = filepath.Join(filepath.Dir(reposDir), "release-assets")
	}
	if cfg.DataDir == "" {
		cfg.DataDir = filepath.Dir(reposDir)
	}
	return &Worker{
		cfg: cfg, st: st, bs: bs, git: git,
		reposDir: reposDir, backupDir: backupDir,
		stop:   make(chan struct{}),
		fsckCh: make(chan int64, 64),
	}
}

func (w *Worker) Start(ctx context.Context) {
	w.wg.Add(2)
	go w.runScheduler(ctx)
	go w.runFsckLoop(ctx)
	slog.Info("storage worker started",
		"scrub_every", w.cfg.ScrubEvery,
		"orphan_gc_every", w.cfg.OrphanGCEvery,
		"log_retain_days", w.cfg.LogRetainDays,
		"artifact_retain_days", w.cfg.ArtifactRetainDays,
		"cache_retain_days", w.cfg.CacheRetainDays,
		"trash_retain_days", w.cfg.TrashRetainDays,
		"backup_targets", len(w.cfg.BackupTargets),
	)
}

func (w *Worker) Stop() {
	close(w.stop)
	w.wg.Wait()
}

// QueueFsck is called from the post-push hook. Non-blocking; drops if backed up.
func (w *Worker) QueueFsck(repoID int64) {
	select {
	case w.fsckCh <- repoID:
	default:
		// channel full = lots of pushes happening; the next scheduled scrub will catch it
	}
}

// =============================================================================
// Scheduler
// =============================================================================

func (w *Worker) runScheduler(ctx context.Context) {
	defer w.wg.Done()
	tick := time.NewTicker(w.cfg.TickInterval)
	defer tick.Stop()

	// Complete the first pass before processing scheduled ticks.
	w.runOnce(ctx)

	for {
		select {
		case <-ctx.Done():
			return
		case <-w.stop:
			return
		case <-tick.C:
			w.runOnce(ctx)
		}
	}
}

func (w *Worker) runOnce(ctx context.Context) {
	lock, err := w.bs.TryLockMaintenance(ctx)
	if err != nil {
		if ctx.Err() == nil {
			slog.Warn("lock shared storage for maintenance", "err", err)
		}
		return
	}
	if lock == nil {
		return
	}
	defer lock.Close()

	if err := w.st.PruneExpiredSAMLState(ctx, time.Now()); err != nil && ctx.Err() == nil {
		slog.Warn("prune expired SAML login state", "err", err)
	}
	if err := w.st.PruneExpiredAuthChallenges(ctx, time.Now()); err != nil && ctx.Err() == nil {
		slog.Warn("prune expired authentication challenges", "err", err)
	}
	if err := w.st.ExpireStorageReservations(ctx); err != nil && ctx.Err() == nil {
		slog.Warn("prune expired storage reservations", "err", err)
	}
	if err := w.bs.PruneStaleUploads(ctx, time.Now()); err != nil && ctx.Err() == nil {
		slog.Warn("prune stale registry uploads", "err", err)
	}
	// Always run the cheap jobs.
	w.runOrphanGCIfDue(ctx)
	w.runRetentionJobs(ctx)
	w.runTrashPurgeIfDue(ctx)
	w.pruneDeletedReleaseAssets(ctx, time.Now())
	w.pruneCache(ctx, time.Now())
	w.runRepoSizeRefreshIfDue(ctx)
	w.recordOrganizationUsage(ctx)
	// Scrub is expensive; throttled.
	w.runScrubIfDue(ctx)
	// Mirror backups (one entry per target per local backup).
	w.runBackupMirrorIfDue(ctx)
	// Trim the storage_jobs table itself.
	_ = w.st.PruneStorageJobs(ctx, 200)
}

func (w *Worker) recordOrganizationUsage(ctx context.Context) {
	ctx, cancel := context.WithTimeout(ctx, 2*time.Minute)
	defer cancel()
	if err := w.st.RecordOrganizationStorageSamples(ctx); err != nil && ctx.Err() == nil {
		slog.Warn("record organization storage samples", "err", err)
	}
	if err := w.st.PruneOrganizationUsage(ctx, time.Now()); err != nil && ctx.Err() == nil {
		slog.Warn("prune organization usage history", "err", err)
	}
}

func (w *Worker) pruneCache(ctx context.Context, now time.Time) {
	ctx, cancel := context.WithTimeout(ctx, 2*time.Minute)
	defer cancel()
	cutoff := now.AddDate(0, 0, -w.cfg.CacheRetainDays)
	for ctx.Err() == nil {
		if err := w.st.PruneExpiredCaches(ctx, cutoff); err != nil {
			slog.Warn("prune expired CI caches", "err", err)
			return
		}
		pending, err := w.st.DueCacheBlobDeletions(ctx, now)
		if err != nil {
			slog.Warn("list CI cache deletions", "err", err)
			return
		}
		if len(pending) == 0 {
			return
		}
		for _, blob := range pending {
			if ctx.Err() != nil {
				return
			}
			if err := w.pruneCacheBlob(ctx, blob); err != nil {
				slog.Warn("delete CI cache blob", "repo_id", blob.RepoID, "err", err)
				if err := w.st.RetryCacheBlobDeletion(ctx, blob.Location, now.Add(time.Hour)); err != nil {
					slog.Warn("schedule CI cache deletion retry", "repo_id", blob.RepoID, "err", err)
					return
				}
			}
		}
	}
}

func (w *Worker) pruneCacheBlob(ctx context.Context, blob store.CacheBlobDeletion) error {
	used, err := w.st.CacheBlobInUse(ctx, blob.Location)
	if err != nil {
		return err
	}
	if !used {
		key, err := store.CacheBlobKey(blob.RepoID, blob.Location)
		if err != nil {
			slog.Warn("skip invalid CI cache location", "repo_id", blob.RepoID, "err", err)
		} else if err := objectstore.Delete(ctx, w.cfg.ObjectStorage, blob.Location, key, w.cfg.DataDir, key); err != nil && !errors.Is(err, os.ErrNotExist) {
			return err
		}
	}
	return w.st.FinishCacheBlobDeletion(ctx, blob.Location)
}

func (w *Worker) pruneDeletedReleaseAssets(ctx context.Context, now time.Time) {
	assets, err := w.st.DueReleaseAssetDeletions(ctx, now)
	if err != nil {
		slog.Warn("list release asset deletions", "err", err)
		return
	}
	for _, asset := range assets {
		if ctx.Err() != nil {
			return
		}
		key, err := store.ReleaseAssetKey(asset.ReleaseID, asset.StoragePath)
		if err == nil {
			err = objectstore.Delete(ctx, w.cfg.ObjectStorage, asset.StoragePath, store.ReleaseAssetObjectPrefix+key, w.cfg.ReleaseAssetsDir, key)
		}
		if err != nil && !errors.Is(err, os.ErrNotExist) {
			slog.Warn("delete release asset failed", "deletion_id", asset.ID, "err", err)
			err = w.st.RetryReleaseAssetDeletion(ctx, asset.ID, now.Add(time.Hour))
		} else {
			err = w.st.FinishReleaseAssetDeletion(ctx, asset.ID)
		}
		if err != nil && ctx.Err() == nil {
			slog.Warn("record release asset deletion outcome", "deletion_id", asset.ID, "err", err)
		}
	}
}

// =============================================================================
// Per-job runners
// =============================================================================

func (w *Worker) runOrphanGCIfDue(ctx context.Context) {
	lock, err := w.bs.TryLockBlobGC(ctx)
	if err != nil {
		if ctx.Err() == nil {
			slog.Warn("lock registry for garbage collection", "err", err)
		}
		return
	}
	if lock == nil {
		return
	}
	defer lock.Close()
	last, err := w.st.LastStorageJob(ctx, "orphan_gc")
	if err == nil && last.Status == "ok" && time.Since(last.StartedAt) < w.cfg.OrphanGCEvery {
		return
	}
	jobID, err := w.st.StartStorageJob(ctx, "orphan_gc")
	if err != nil {
		slog.Warn("start registry garbage collection", "err", err)
		return
	}
	seen, deleted, err := w.bs.PruneOrphanBlobs(ctx)
	status, notes := "ok", fmt.Sprintf("freed %d orphaned blobs", deleted)
	if err != nil {
		status, notes = "failed", err.Error()
	}
	finishCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 3*time.Second)
	defer cancel()
	if err := w.st.FinishStorageJob(finishCtx, jobID, status, seen, deleted, notes); err != nil {
		slog.Warn("record registry garbage collection outcome", "err", err)
	}
}

func (w *Worker) runRetentionJobs(ctx context.Context) {
	// Job logs.
	if w.due(ctx, "log_prune", 24*time.Hour) {
		jobID, _ := w.st.StartStorageJob(ctx, "log_prune")
		cutoff := time.Now().AddDate(0, 0, -w.cfg.LogRetainDays)
		n, err := w.st.PruneJobLogs(ctx, cutoff)
		if err != nil {
			_ = w.st.FinishStorageJob(ctx, jobID, "failed", 0, 0, err.Error())
		} else {
			_ = w.st.FinishStorageJob(ctx, jobID, "ok", n, n,
				fmt.Sprintf("deleted %d log lines older than %s", n, cutoff.Format("2006-01-02")))
		}
	}
	// Artifacts.
	if w.due(ctx, "artifact_prune", 24*time.Hour) {
		jobID, _ := w.st.StartStorageJob(ctx, "artifact_prune")
		cutoff := time.Now().AddDate(0, 0, -w.cfg.ArtifactRetainDays)
		olds, err := w.st.ListOldArtifacts(ctx, cutoff)
		if err != nil {
			_ = w.st.FinishStorageJob(ctx, jobID, "failed", 0, 0, err.Error())
			return
		}
		acted, err := w.pruneArtifactFiles(ctx, olds)
		if err != nil {
			_ = w.st.FinishStorageJob(ctx, jobID, "failed", int64(len(olds)), acted, err.Error())
			return
		}
		reports, err := w.st.PruneDependencyReports(ctx, cutoff)
		if err != nil {
			_ = w.st.FinishStorageJob(ctx, jobID, "failed", int64(len(olds)), acted, err.Error())
			return
		}
		sastReports, err := w.st.PruneSASTReports(ctx, cutoff)
		if err != nil {
			_ = w.st.FinishStorageJob(ctx, jobID, "failed", int64(len(olds))+reports, acted+reports, err.Error())
			return
		}
		totalReports := reports + sastReports
		_ = w.st.FinishStorageJob(ctx, jobID, "ok", int64(len(olds))+totalReports, acted+totalReports,
			fmt.Sprintf("deleted %d artifacts, %d dependency reports and %d SAST reports older than %s", acted, reports, sastReports, cutoff.Format("2006-01-02")))
	}
}

func (w *Worker) pruneArtifactFiles(ctx context.Context, candidates []store.ArtifactPruneCandidate) (int64, error) {
	var deleted int64
	var firstErr error
	for _, artifact := range candidates {
		if !artifact.KeepFile {
			if err := w.removeArtifact(ctx, artifact); err != nil {
				if firstErr == nil {
					firstErr = fmt.Errorf("remove artifact %d: %w", artifact.ID, err)
				}
				continue
			}
		}
		if err := w.st.DeleteArtifactByID(ctx, artifact.ID); err != nil {
			if firstErr == nil {
				firstErr = fmt.Errorf("remove artifact %d metadata: %w", artifact.ID, err)
			}
			continue
		}
		deleted++
	}
	return deleted, firstErr
}

func (w *Worker) removeArtifact(ctx context.Context, artifact store.ArtifactPruneCandidate) error {
	if remoteKey, remote := strings.CutPrefix(artifact.Path, objectstore.RemotePrefix); remote {
		key, err := store.SharedArtifactKey(artifact.PipelineID, artifact.JobID, artifact.Path)
		if err != nil || key != remoteKey {
			return errors.New("invalid shared artifact location")
		}
		if w.cfg.ObjectStorage == nil {
			return objectstore.ErrUnavailable
		}
		err = w.cfg.ObjectStorage.Delete(ctx, key)
		if errors.Is(err, os.ErrNotExist) {
			return nil
		}
		return err
	}
	key, err := store.CIArtifactKey(artifact.PipelineID, artifact.JobID, artifact.Path)
	if err != nil {
		return err
	}
	root, err := os.OpenRoot(w.cfg.ArtifactsDir)
	if err != nil {
		return err
	}
	defer root.Close()
	err = root.Remove(key)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	return err
}

func (w *Worker) runTrashPurgeIfDue(ctx context.Context) {
	if !w.due(ctx, "trash_purge", 24*time.Hour) {
		return
	}
	jobID, _ := w.st.StartStorageJob(ctx, "trash_purge")
	cutoff := time.Now().AddDate(0, 0, -w.cfg.TrashRetainDays)
	allTrash, err := w.st.ListTrash(ctx, w.cfg.TrashRetainDays)
	if err != nil {
		_ = w.st.FinishStorageJob(ctx, jobID, "failed", 0, 0, err.Error())
		return
	}
	var total int64
	diskRemoved := 0
	var firstError error
	for _, t := range allTrash {
		if t.Kind != "repo" || !t.DeletedAt.Before(cutoff) {
			continue
		}
		if _, ok := repoDirUnder(w.reposDir, t.Owner, t.Name); !ok {
			slog.Warn("trash purge: invalid repository path", "id", t.ID)
			continue
		}
		deleted, cleaned, err := w.purgeExpiredRepository(ctx, t, cutoff)
		if deleted {
			total++
		}
		if cleaned {
			diskRemoved++
		}
		if err != nil {
			slog.Warn("trash purge: repository deletion failed", "id", t.ID, "error", err)
			if firstError == nil {
				firstError = err
			}
		}
	}
	counts, err := w.st.PurgeTrashAfterRepositories(ctx, cutoff)
	if firstError == nil {
		firstError = err
	}
	for _, n := range counts {
		total += int64(n)
	}
	if firstError != nil {
		_ = w.st.FinishStorageJob(ctx, jobID, "failed", total, total, firstError.Error())
		return
	}
	_ = w.st.FinishStorageJob(ctx, jobID, "ok", total, total,
		fmt.Sprintf("hard-deleted %d rows + %d on-disk repos older than %s",
			total, diskRemoved, cutoff.Format("2006-01-02")))
}

func (w *Worker) purgeExpiredRepository(ctx context.Context, item store.TrashItem, cutoff time.Time) (deleted, cleaned bool, err error) {
	lockCtx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	queue, err := w.git.LockMergeQueue(lockCtx, item.ID)
	if err != nil {
		return false, false, err
	}
	defer queue.Close()
	location, err := w.git.LockRepositoryLocation(lockCtx, item.ID, true)
	if err != nil {
		return false, false, err
	}
	defer location.Close()
	var parked string
	deleted, err = w.st.DeleteRepositoryWithFiles(ctx, item.ID, item.Owner, item.Name, &cutoff, func(includeWiki bool) error {
		var parkErr error
		parked, parkErr = w.git.ParkRepository(item.Owner, item.Name, item.ID, includeWiki)
		return parkErr
	})
	if err != nil && parked != "" {
		return false, false, fmt.Errorf("deletion outcome uncertain; kept repository at %s: %w", parked, err)
	}
	if !deleted || parked == "" {
		return deleted, false, err
	}
	err = os.RemoveAll(parked)
	return true, err == nil, err
}

func (w *Worker) runRepoSizeRefreshIfDue(ctx context.Context) {
	if !w.due(ctx, "repo_size", 6*time.Hour) {
		return
	}
	jobID, _ := w.st.StartStorageJob(ctx, "repo_size")
	repos, err := w.st.ListAccessibleRepos(ctx, 0, true)
	if err != nil {
		_ = w.st.FinishStorageJob(ctx, jobID, "failed", 0, 0, err.Error())
		return
	}
	updated := 0
	for _, r := range repos {
		path := filepath.Join(w.reposDir, r.OwnerUsername, r.Name+".git")
		if w.refreshRepoSize(ctx, r.ID, path) {
			updated++
		}
	}
	_ = w.st.FinishStorageJob(ctx, jobID, "ok", int64(len(repos)), int64(updated),
		fmt.Sprintf("refreshed size for %d/%d repos", updated, len(repos)))
}

func (w *Worker) refreshRepoSize(ctx context.Context, repoID int64, path string) bool {
	baseline, err := w.st.GetRepoSize(ctx, repoID)
	if err != nil {
		return false
	}
	size, err := gitsvc.RepositoryStorageBytes(path)
	if err != nil {
		return false
	}
	return size == baseline || w.st.UpdateRepoSizeIfUnchanged(ctx, repoID, baseline, size) == nil
}

func (w *Worker) runScrubIfDue(ctx context.Context) {
	if !w.due(ctx, "scrub", w.cfg.ScrubEvery) {
		return
	}
	jobID, _ := w.st.StartStorageJob(ctx, "scrub")
	blobs, err := w.st.AllBlobs(ctx)
	if err != nil {
		_ = w.st.FinishStorageJob(ctx, jobID, "failed", 0, 0, err.Error())
		return
	}
	var bytesProcessed int64
	bad := 0
	checked := 0
	for _, b := range blobs {
		if bytesProcessed >= w.cfg.ScrubBytesPerRun {
			break
		}
		path, ok := w.bs.PathForDigest(b.Digest)
		if !ok {
			continue
		}
		f, err := os.Open(path)
		if err != nil {
			bad++
			slog.Warn("scrub: open failed", "digest", b.Digest, "err", err)
			continue
		}
		h := sha256.New()
		n, err := io.Copy(h, f)
		f.Close()
		if err != nil {
			bad++
			continue
		}
		got := "sha256:" + hex.EncodeToString(h.Sum(nil))
		bytesProcessed += n
		checked++
		if got != b.Digest {
			bad++
			slog.Error("scrub: checksum mismatch", "expected", b.Digest, "got", got, "path", path)
		}
	}
	notes := fmt.Sprintf("verified %d blobs (%d bytes), %d bad", checked, bytesProcessed, bad)
	status := "ok"
	if bad > 0 {
		status = "failed"
	}
	_ = w.st.FinishStorageJob(ctx, jobID, status, int64(checked), int64(bad), notes)
}

// =============================================================================
// Mirror backup
// =============================================================================

func (w *Worker) runBackupMirrorIfDue(ctx context.Context) {
	if len(w.cfg.BackupTargets) == 0 {
		return
	}
	files, err := backup.List(w.backupDir, false)
	if err != nil || len(files) == 0 {
		return
	}
	srcPath := filepath.Join(w.backupDir, files[0].Name)
	for _, target := range w.cfg.BackupTargets {
		due, err := w.st.BackupMirrorNeedsAttempt(ctx, target, files[0].Name, time.Now())
		if err != nil {
			slog.Warn("read backup mirror state", "err", err)
			continue
		}
		if due {
			w.mirrorOnce(ctx, target, srcPath)
		}
	}
}

func (w *Worker) mirrorOnce(ctx context.Context, target, srcPath string) {
	jobID, err := w.st.StartMirrorRun(ctx, target, filepath.Base(srcPath))
	if err != nil {
		slog.Warn("record backup mirror attempt", "err", err)
		return
	}
	info, _ := os.Stat(srcPath)
	var bytes int64
	if info != nil {
		bytes = info.Size()
	}

	var cmd *exec.Cmd
	switch {
	case strings.HasPrefix(target, "rsync:"):
		dst := strings.TrimPrefix(target, "rsync:")
		cmd = exec.CommandContext(ctx, "rsync", "-az", "--partial-dir=.forged-partial", "--", srcPath, dst+"/")
	case strings.HasPrefix(target, "s3:"):
		// Requires aws or s5cmd CLI; we use `aws s3 cp` if available, else fail gracefully.
		dst := strings.TrimPrefix(target, "s3:")
		if _, err := exec.LookPath("aws"); err != nil {
			w.mirrorFailed(ctx, jobID, "aws CLI not found")
			return
		}
		cmd = exec.CommandContext(ctx, "aws", "s3", "cp", srcPath, "s3://"+dst+"/")
	default:
		w.mirrorFailed(ctx, jobID, "unsupported target scheme")
		return
	}
	out, err := cmd.CombinedOutput()
	if err != nil {
		w.mirrorFailed(ctx, jobID, fmt.Sprintf("%v: %s", err, strings.TrimSpace(string(out))))
		return
	}
	_ = w.st.FinishMirrorRun(ctx, jobID, "ok", bytes, "")
}

// mirrorFailed records a failed mirror upload in the run history and bumps
// forged_backup_mirror_failed_total.
func (w *Worker) mirrorFailed(ctx context.Context, jobID int64, msg string) {
	metrics.BackupMirrorFailed()
	slog.Warn("backup mirror failed", "err", msg)
	_ = w.st.FinishMirrorRun(ctx, jobID, "failed", 0, msg)
}

// =============================================================================
// Post-push fsck loop
// =============================================================================

func (w *Worker) runFsckLoop(ctx context.Context) {
	defer w.wg.Done()
	for {
		select {
		case <-ctx.Done():
			return
		case <-w.stop:
			return
		case repoID := <-w.fsckCh:
			w.fsckOne(ctx, repoID)
		}
	}
}

func (w *Worker) fsckOne(ctx context.Context, repoID int64) {
	repo, err := w.st.GetRepoByID(ctx, repoID)
	if err != nil {
		return
	}
	jobID, _ := w.st.StartStorageJob(ctx, "fsck")
	repoPath := filepath.Join(w.reposDir, repo.OwnerUsername, repo.Name+".git")
	w.refreshRepoSize(ctx, repoID, repoPath)
	cmd := exec.CommandContext(ctx, "git", "-C", repoPath, "fsck", "--no-progress", "--no-dangling")
	out, err := cmd.CombinedOutput()
	msg := strings.TrimSpace(string(out))
	ok := err == nil
	if !ok {
		msg = fmt.Sprintf("%v: %s", err, msg)
	}
	_ = w.st.SetRepoFsck(ctx, repoID, ok, msg)
	status := "ok"
	if !ok {
		status = "failed"
	}
	_ = w.st.FinishStorageJob(ctx, jobID, status, 1, 0,
		fmt.Sprintf("repo=%s/%s msg=%s", repo.OwnerUsername, repo.Name, truncate(msg, 200)))
}

// =============================================================================
// Helpers
// =============================================================================

// repoDirUnder returns <reposDir>/<owner>/<name>.git, or ok=false if the
// owner/name (read back from the DB) would escape reposDir.
func repoDirUnder(reposDir, owner, name string) (string, bool) {
	for _, seg := range append(strings.Split(owner, "/"), name) {
		if seg == "" || seg == "." || seg == ".." || strings.ContainsAny(seg, "/\\\x00") {
			return "", false
		}
	}
	return filepath.Join(reposDir, owner, name+".git"), true
}

// due returns true if there's no recent successful run of `kind` within `every`.
func (w *Worker) due(ctx context.Context, kind string, every time.Duration) bool {
	last, err := w.st.LastStorageJob(ctx, kind)
	if err != nil {
		return true
	}
	if last.Status == "running" {
		// Older than every*2 → assume stuck, retry.
		return time.Since(last.StartedAt) > every*2
	}
	return time.Since(last.StartedAt) > every
}

func truncate(s string, n int) string {
	if len(s) <= n {
		return s
	}
	return s[:n] + "…"
}
