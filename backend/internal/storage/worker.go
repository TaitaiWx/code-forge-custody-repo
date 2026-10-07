// Package storage runs background housekeeping: integrity scrubs, orphan
// blob GC, CI log + artifact pruning, trash hard-delete, and post-push
// git-fsck. One goroutine, one ticker, all jobs share a transactional
// `storage_jobs` history row so the admin can see "last successful run"
// for everything.
package storage

import (
	"context"
	"crypto/sha256"
	"database/sql"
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

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/metrics"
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
	TrashRetainDays    int           // soft-delete grace period (default 30)
	BackupTargets      []string      // "rsync:user@host:/path" or "s3:bucket/prefix"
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

	// First-pass: kick GC + retention immediately on boot so a freshly-restarted
	// instance with stale state cleans up quickly.
	// Tracked by wg so Stop() doesn't return while it still uses the store.
	w.wg.Add(1)
	go func() {
		defer w.wg.Done()
		w.runOnce(ctx)
	}()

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
	// Always run the cheap jobs.
	w.runOrphanGCIfDue(ctx)
	w.runRetentionJobs(ctx)
	w.runTrashPurgeIfDue(ctx)
	w.runRepoSizeRefreshIfDue(ctx)
	// Scrub is expensive; throttled.
	w.runScrubIfDue(ctx)
	// Mirror backups (one entry per target per local backup).
	w.runBackupMirrorIfDue(ctx)
	// Trim the storage_jobs table itself.
	_ = w.st.PruneStorageJobs(ctx, 200)
}

// =============================================================================
// Per-job runners
// =============================================================================

func (w *Worker) runOrphanGCIfDue(ctx context.Context) {
	if !w.due(ctx, "orphan_gc", w.cfg.OrphanGCEvery) {
		return
	}
	jobID, _ := w.st.StartStorageJob(ctx, "orphan_gc")
	digests, err := w.st.FindOrphanedBlobs(ctx)
	if err != nil {
		_ = w.st.FinishStorageJob(ctx, jobID, "failed", 0, 0, err.Error())
		return
	}
	deleted := 0
	for _, d := range digests {
		// FindOrphanedBlobs only matches package_versions.digest, which for
		// Docker is the manifest digest. Layer + config blobs are referenced
		// only from the manifest JSON (metadata); without this check every
		// image layer older than 24h was deleted and the image became
		// unpullable.
		if w.blobReferencedByManifest(ctx, d) {
			continue
		}
		// Best-effort disk delete (BlobStore knows the on-disk layout).
		if path, ok := w.bs.PathForDigest(d); ok {
			_ = os.Remove(path)
		}
		if err := w.st.DeleteBlob(ctx, d); err == nil {
			deleted++
		}
	}
	_ = w.st.FinishStorageJob(ctx, jobID, "ok", int64(len(digests)), int64(deleted),
		fmt.Sprintf("freed %d orphaned blobs", deleted))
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
		acted := 0
		for _, a := range olds {
			if a.Path != "" {
				_ = os.Remove(a.Path)
			}
			if err := w.st.DeleteArtifactByID(ctx, a.ID); err == nil {
				acted++
			}
		}
		_ = w.st.FinishStorageJob(ctx, jobID, "ok", int64(len(olds)), int64(acted),
			fmt.Sprintf("deleted %d artifacts older than %s", acted, cutoff.Format("2006-01-02")))
	}
}

func (w *Worker) runTrashPurgeIfDue(ctx context.Context) {
	if !w.due(ctx, "trash_purge", 24*time.Hour) {
		return
	}
	jobID, _ := w.st.StartStorageJob(ctx, "trash_purge")
	cutoff := time.Now().AddDate(0, 0, -w.cfg.TrashRetainDays)
	// Snapshot what's about to be hard-deleted so we can also clean disk for repos.
	allTrash, _ := w.st.ListTrash(ctx, w.cfg.TrashRetainDays)
	purgeTargets := []string{}
	for _, t := range allTrash {
		if t.Kind == "repo" && t.DeletedAt.Before(cutoff) {
			// RemoveAll on a DB-sourced path: refuse anything that resolves
			// outside reposDir (e.g. a name like "../../etc").
			p, ok := repoDirUnder(w.reposDir, t.Owner, t.Name)
			if !ok {
				slog.Warn("trash purge: refusing out-of-tree repo path", "owner", t.Owner, "name", t.Name)
				continue
			}
			purgeTargets = append(purgeTargets, p)
		}
	}
	counts, err := w.st.PurgeTrash(ctx, cutoff)
	if err != nil {
		_ = w.st.FinishStorageJob(ctx, jobID, "failed", 0, 0, err.Error())
		return
	}
	// Best-effort disk cleanup for purged repos.
	diskRemoved := 0
	for _, p := range purgeTargets {
		if err := os.RemoveAll(p); err == nil {
			diskRemoved++
		}
	}
	total := int64(0)
	for _, n := range counts {
		total += int64(n)
	}
	_ = w.st.FinishStorageJob(ctx, jobID, "ok", total, total,
		fmt.Sprintf("hard-deleted %d rows + %d on-disk repos older than %s",
			total, diskRemoved, cutoff.Format("2006-01-02")))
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
		size, err := dirSize(path)
		if err != nil {
			continue
		}
		_ = w.st.UpdateRepoSize(ctx, r.ID, size)
		updated++
	}
	_ = w.st.FinishStorageJob(ctx, jobID, "ok", int64(len(repos)), int64(updated),
		fmt.Sprintf("refreshed size for %d/%d repos", updated, len(repos)))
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
	if !w.due(ctx, "backup_mirror", time.Hour) {
		return
	}
	// Find newest backup file.
	entries, err := os.ReadDir(w.backupDir)
	if err != nil {
		return
	}
	var latest os.DirEntry
	var latestMod time.Time
	for _, e := range entries {
		if !strings.HasPrefix(e.Name(), "forged-") {
			continue
		}
		info, err := e.Info()
		if err != nil {
			continue
		}
		if info.ModTime().After(latestMod) {
			latest = e
			latestMod = info.ModTime()
		}
	}
	if latest == nil {
		return
	}
	srcPath := filepath.Join(w.backupDir, latest.Name())
	for _, target := range w.cfg.BackupTargets {
		w.mirrorOnce(ctx, target, srcPath)
	}
}

func (w *Worker) mirrorOnce(ctx context.Context, target, srcPath string) {
	jobID, _ := w.st.StartMirrorRun(ctx, target, filepath.Base(srcPath))
	info, _ := os.Stat(srcPath)
	var bytes int64
	if info != nil {
		bytes = info.Size()
	}

	var cmd *exec.Cmd
	switch {
	case strings.HasPrefix(target, "rsync:"):
		dst := strings.TrimPrefix(target, "rsync:")
		cmd = exec.CommandContext(ctx, "rsync", "-az", "--partial", srcPath, dst+"/")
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

// blobReferencedByManifest reports whether any package version's metadata
// (e.g. a Docker manifest body) mentions the digest. Errors count as
// "referenced": GC must never delete on uncertainty.
func (w *Worker) blobReferencedByManifest(ctx context.Context, digest string) bool {
	var one int
	err := w.st.DB().QueryRowContext(ctx,
		`SELECT 1 FROM package_versions WHERE instr(metadata, ?) > 0 LIMIT 1`, digest).Scan(&one)
	return !errors.Is(err, sql.ErrNoRows)
}

// repoDirUnder returns <reposDir>/<owner>/<name>.git, or ok=false if the
// owner/name (read back from the DB) would escape reposDir.
func repoDirUnder(reposDir, owner, name string) (string, bool) {
	for _, seg := range []string{owner, name} {
		if seg == "" || seg == "." || seg == ".." || strings.ContainsAny(seg, `/\`) {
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

func dirSize(root string) (int64, error) {
	var sum int64
	err := filepath.Walk(root, func(_ string, info os.FileInfo, err error) error {
		if err != nil {
			return nil
		}
		if !info.IsDir() {
			sum += info.Size()
		}
		return nil
	})
	return sum, err
}

func truncate(s string, n int) string {
	if len(s) <= n {
		return s
	}
	return s[:n] + "…"
}
