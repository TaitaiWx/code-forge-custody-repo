package storage

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/metrics"
	"github.com/fengwenxuan/forged/internal/objectstore"
	"github.com/fengwenxuan/forged/internal/registry"
	"github.com/fengwenxuan/forged/internal/store"
)

// seedDir holds a migrated DB with user "alice" and repo alice/app built once
// per package run; migrations + argon2 are slow under -race.
var seedDir string

func TestMain(m *testing.M) {
	// Seeding hashes passwords; production argon2id params are slow under -race.
	store.UseFastPasswordHashingForTests()
	dir, err := os.MkdirTemp("", "forged-storage-seed-")
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	if err := buildSeed(dir); err != nil {
		fmt.Fprintln(os.Stderr, "seed:", err)
		_ = os.RemoveAll(dir)
		os.Exit(1)
	}
	seedDir = dir
	code := m.Run()
	_ = os.RemoveAll(dir)
	os.Exit(code)
}

func buildSeed(dir string) error {
	ctx := context.Background()
	st, err := store.Open(filepath.Join(dir, "forged.db"))
	if err != nil {
		return err
	}
	defer st.Close()
	if err := st.Migrate(ctx); err != nil {
		return err
	}
	uid, err := st.CreateUser(ctx, "alice", "alice@example.com", "pw-alice-123456", false)
	if err != nil {
		return err
	}
	if _, err := st.CreateRepo(ctx, uid, "app", "", false); err != nil {
		return err
	}
	g := gitsvc.New(filepath.Join(dir, "repos"))
	if err := g.Init("alice", "app", "main"); err != nil {
		return err
	}
	_, err = g.InitFirstCommit("alice", "app", "main", "README.md", "hello\n", "Alice", "a@example.com", "init")
	return err
}

type fixture struct {
	w         *Worker
	st        *store.Store
	bs        *registry.BlobStore
	git       *gitsvc.Service
	dir       string
	reposDir  string
	backupDir string
	alice     *store.User
	repo      *store.Repo
}

func newFixture(t *testing.T, cfg Config) *fixture {
	t.Helper()
	dir := t.TempDir()
	if err := os.CopyFS(dir, os.DirFS(seedDir)); err != nil {
		t.Fatal(err)
	}
	st, err := store.Open(filepath.Join(dir, "forged.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { st.Close() })
	bs, err := registry.New(dir, st)
	if err != nil {
		t.Fatal(err)
	}
	f := &fixture{
		st: st, bs: bs, dir: dir,
		reposDir:  filepath.Join(dir, "repos"),
		backupDir: filepath.Join(dir, "backups"),
	}
	if err := os.MkdirAll(f.backupDir, 0o755); err != nil {
		t.Fatal(err)
	}
	f.git = gitsvc.New(f.reposDir)
	f.w = New(cfg, st, bs, f.git, f.reposDir, f.backupDir)
	ctx := context.Background()
	if f.alice, err = st.GetUserByUsername(ctx, "alice"); err != nil {
		t.Fatal(err)
	}
	if f.repo, err = st.GetRepo(ctx, "alice", "app"); err != nil {
		t.Fatal(err)
	}
	return f
}

func (f *fixture) exec(t *testing.T, q string, args ...any) {
	t.Helper()
	if _, err := f.st.DB().Exec(q, args...); err != nil {
		t.Fatalf("%s: %v", q, err)
	}
}

// putBlob writes content to the blob store and registers it in package_blobs.
func (f *fixture) putBlob(t *testing.T, content string, age time.Duration) (digest, path string) {
	t.Helper()
	d, n, err := f.bs.WriteBlob(strings.NewReader(content))
	if err != nil {
		t.Fatal(err)
	}
	if err := f.st.UpsertBlob(context.Background(), d, n, "application/octet-stream"); err != nil {
		t.Fatal(err)
	}
	f.exec(t, `UPDATE package_blobs SET created_at = ? WHERE digest = ?`,
		time.Now().Add(-age).UTC().Format(time.RFC3339Nano), d)
	p, ok := f.bs.PathForDigest(d)
	if !ok {
		t.Fatalf("no path for %s", d)
	}
	return d, p
}

func (f *fixture) lastJob(t *testing.T, kind string) *store.StorageJob {
	t.Helper()
	j, err := f.st.LastStorageJob(context.Background(), kind)
	if err != nil {
		t.Fatalf("no %s job recorded: %v", kind, err)
	}
	return j
}

func (f *fixture) jobCount(t *testing.T, kind string) int {
	t.Helper()
	var n int
	if err := f.st.DB().QueryRow(`SELECT COUNT(*) FROM storage_jobs WHERE kind = ?`, kind).Scan(&n); err != nil {
		t.Fatal(err)
	}
	return n
}

func exists(p string) bool {
	_, err := os.Stat(p)
	return err == nil
}

func blobRow(t *testing.T, f *fixture, d string) bool {
	t.Helper()
	_, ok, err := f.st.HasBlob(context.Background(), d)
	if err != nil {
		t.Fatal(err)
	}
	return ok
}

// ---------------- config ----------------

func TestConfigDefaults(t *testing.T) {
	var c Config
	c.defaults()
	if c.TickInterval != time.Hour || c.ScrubEvery != 7*24*time.Hour || c.ScrubBytesPerRun != 5<<30 ||
		c.OrphanGCEvery != 6*time.Hour || c.LogRetainDays != 30 || c.ArtifactRetainDays != 30 || c.TrashRetainDays != 30 {
		t.Fatalf("defaults: %+v", c)
	}
	c = Config{TickInterval: time.Minute, LogRetainDays: 3, TrashRetainDays: 1}
	c.defaults()
	if c.TickInterval != time.Minute || c.LogRetainDays != 3 || c.TrashRetainDays != 1 {
		t.Fatalf("explicit values overwritten: %+v", c)
	}
}

// ---------------- scheduling ----------------

func TestDue(t *testing.T) {
	f := newFixture(t, Config{})
	ctx := context.Background()
	if !f.w.due(ctx, "orphan_gc", time.Hour) {
		t.Fatal("never-run job must be due")
	}
	id, _ := f.st.StartStorageJob(ctx, "orphan_gc")
	if f.w.due(ctx, "orphan_gc", time.Hour) {
		t.Fatal("job running right now must not be due")
	}
	f.exec(t, `UPDATE storage_jobs SET started_at = ? WHERE id = ?`,
		time.Now().Add(-3*time.Hour).UTC().Format(time.RFC3339Nano), id)
	if !f.w.due(ctx, "orphan_gc", time.Hour) {
		t.Fatal("job stuck in running for > 2*every must be retried")
	}
	_ = f.st.FinishStorageJob(ctx, id, "ok", 0, 0, "")
	f.exec(t, `UPDATE storage_jobs SET started_at = ? WHERE id = ?`,
		time.Now().Add(-30*time.Minute).UTC().Format(time.RFC3339Nano), id)
	if f.w.due(ctx, "orphan_gc", time.Hour) {
		t.Fatal("recent successful run must not be due")
	}
	f.exec(t, `UPDATE storage_jobs SET started_at = ? WHERE id = ?`,
		time.Now().Add(-2*time.Hour).UTC().Format(time.RFC3339Nano), id)
	if !f.w.due(ctx, "orphan_gc", time.Hour) {
		t.Fatal("stale successful run must be due")
	}
}

// ---------------- orphan GC ----------------

func TestOrphanGC(t *testing.T) {
	f := newFixture(t, Config{})
	ctx := context.Background()
	old := 48 * time.Hour

	orphan, orphanPath := f.putBlob(t, "orphan layer", old)
	recent, recentPath := f.putBlob(t, "fresh upload, manifest not pushed yet", time.Minute)
	layer, layerPath := f.putBlob(t, "docker layer referenced only from the manifest", old)
	config, configPath := f.putBlob(t, `{"architecture":"amd64"}`, old)
	manifestBody := fmt.Sprintf(`{"schemaVersion":2,"config":{"digest":%q},"layers":[{"digest":%q}]}`, config, layer)
	manifest, manifestPath := f.putBlob(t, manifestBody, old)

	pkg, err := f.st.UpsertPackage(ctx, f.alice.ID, "alice", "docker", "", "img")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.st.UpsertPackageVersion(ctx, pkg.ID, "latest", manifest, manifestBody, int64(len(manifestBody)), f.alice.ID); err != nil {
		t.Fatal(err)
	}

	f.w.runOrphanGCIfDue(ctx)

	if exists(orphanPath) || blobRow(t, f, orphan) {
		t.Fatal("old unreferenced blob not collected")
	}
	for name, kept := range map[string][2]string{
		"recent":   {recent, recentPath},
		"manifest": {manifest, manifestPath},
		"layer":    {layer, layerPath},
		"config":   {config, configPath},
	} {
		if !exists(kept[1]) || !blobRow(t, f, kept[0]) {
			t.Errorf("%s blob was garbage-collected", name)
		}
	}
	j := f.lastJob(t, "orphan_gc")
	if j.Status != "ok" || j.ItemsActed != 1 {
		t.Fatalf("job record: %+v", j)
	}

	// Not due again right away.
	f.w.runOrphanGCIfDue(ctx)
	if n := f.jobCount(t, "orphan_gc"); n != 1 {
		t.Fatalf("GC re-ran before interval: %d runs", n)
	}
}

func TestOrphanGCKeepsLayersOfUntaggedIndexChildren(t *testing.T) {
	f := newFixture(t, Config{})
	ctx := t.Context()
	old := 48 * time.Hour
	layer, layerPath := f.putBlob(t, "layer of untagged image", old)
	childBody := fmt.Sprintf(`{"schemaVersion":2,"layers":[{"digest":%q}]}`, layer)
	child, childPath := f.putBlob(t, childBody, old)
	indexBody := fmt.Sprintf(`{"schemaVersion":2,"manifests":[{"digest":%q}]}`, child)
	index, indexPath := f.putBlob(t, indexBody, old)
	orphan, orphanPath := f.putBlob(t, "unrelated old payload", old)
	pkg, err := f.st.UpsertPackage(ctx, f.alice.ID, "alice", "docker", "", "multiarch")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.st.UpsertPackageVersion(ctx, pkg.ID, "latest", index, indexBody, int64(len(indexBody)), f.alice.ID); err != nil {
		t.Fatal(err)
	}

	f.w.runOrphanGCIfDue(ctx)

	for digest, path := range map[string]string{index: indexPath, child: childPath, layer: layerPath} {
		if !exists(path) || !blobRow(t, f, digest) {
			t.Errorf("index lost referenced blob %s", digest)
		}
	}
	if exists(orphanPath) || blobRow(t, f, orphan) {
		t.Fatal("unrelated old blob was not collected")
	}
}

// ---------------- scrub ----------------

func TestScrubDetectsCorruptionAndMissingFiles(t *testing.T) {
	f := newFixture(t, Config{})
	ctx := context.Background()
	_, _ = f.putBlob(t, "good blob", 0)
	_, badPath := f.putBlob(t, "will be bit-rotted", 0)
	_, gonePath := f.putBlob(t, "will vanish", 0)
	if err := os.WriteFile(badPath, []byte("tampered"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.Remove(gonePath); err != nil {
		t.Fatal(err)
	}
	// A row with a malformed digest must be skipped, not crash the scrubber.
	f.exec(t, `INSERT INTO package_blobs (digest, size, created_at) VALUES ('sha256:../../etc/passwd', 1, ?)`,
		time.Now().UTC().Format(time.RFC3339Nano))

	f.w.runScrubIfDue(ctx)
	j := f.lastJob(t, "scrub")
	if j.Status != "failed" || j.ItemsActed != 2 || j.ItemsSeen != 2 {
		t.Fatalf("scrub result: %+v", j)
	}
	if !strings.Contains(j.Notes, "2 bad") {
		t.Fatalf("notes: %q", j.Notes)
	}
}

func TestScrubCleanAndByteBudget(t *testing.T) {
	f := newFixture(t, Config{ScrubBytesPerRun: 1})
	for i := 0; i < 3; i++ {
		f.putBlob(t, fmt.Sprintf("blob-%d", i), 0)
	}
	f.w.runScrubIfDue(context.Background())
	j := f.lastJob(t, "scrub")
	if j.Status != "ok" || j.ItemsSeen != 1 || j.ItemsActed != 0 {
		t.Fatalf("budget not honored / clean scrub flagged: %+v", j)
	}
}

// ---------------- retention ----------------

func TestRetentionPrunesOldLogsAndArtifacts(t *testing.T) {
	f := newFixture(t, Config{LogRetainDays: 7, ArtifactRetainDays: 7})
	ctx := context.Background()
	oldTS := time.Now().AddDate(0, 0, -30).UTC().Format(time.RFC3339Nano)
	newTS := time.Now().UTC().Format(time.RFC3339Nano)

	oldArt := filepath.Join(f.dir, "artifacts", "1", "1", "old.zip")
	newArt := filepath.Join(f.dir, "artifacts", "1", "1", "new.zip")
	legacyPath := filepath.Join(t.TempDir(), "artifacts", "1", "1", "old.zip")
	for _, name := range []string{oldArt, newArt, legacyPath} {
		if err := os.MkdirAll(filepath.Dir(name), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(name, []byte("zip"), 0o644); err != nil {
			t.Fatal(err)
		}
	}

	// Rows only; the CI tables' FK parents are irrelevant to retention.
	f.exec(t, `PRAGMA foreign_keys = OFF`)
	f.exec(t, `INSERT INTO job_logs (job_id, seq, timestamp, line) VALUES (1, 1, ?, 'old'), (1, 2, ?, 'new')`, oldTS, newTS)
	f.exec(t, `INSERT INTO ci_artifacts (pipeline_id, job_id, name, size_bytes, storage_path, created_at) VALUES
		(1, 1, 'old', 3, ?, ?), (1, 1, 'new', 3, '1/1/new.zip', ?), (1, 1, 'new', 3, '1/1/new.zip', ?)`,
		legacyPath, oldTS, oldTS, newTS)
	f.exec(t, `PRAGMA foreign_keys = ON`)

	f.w.runRetentionJobs(ctx)

	var logs, arts int
	_ = f.st.DB().QueryRow(`SELECT COUNT(*) FROM job_logs`).Scan(&logs)
	_ = f.st.DB().QueryRow(`SELECT COUNT(*) FROM ci_artifacts`).Scan(&arts)
	if logs != 1 || arts != 1 {
		t.Fatalf("after prune: %d logs, %d artifacts (want 1/1)", logs, arts)
	}
	if exists(oldArt) || !exists(newArt) {
		t.Fatalf("artifact files: old=%v new=%v", exists(oldArt), exists(newArt))
	}
	if !exists(legacyPath) {
		t.Fatal("retention changed the original artifact outside the restored storage")
	}
	if j := f.lastJob(t, "log_prune"); j.Status != "ok" || j.ItemsActed != 1 {
		t.Fatalf("log_prune: %+v", j)
	}
	if j := f.lastJob(t, "artifact_prune"); j.Status != "ok" || j.ItemsActed != 2 {
		t.Fatalf("artifact_prune: %+v", j)
	}
}

type sharedPruneProbe struct {
	objectstore.Store
	key string
	err error
}

func (p *sharedPruneProbe) Delete(_ context.Context, key string) error {
	p.key = key
	return p.err
}

func TestRetentionRetriesFailedSharedArtifactDeletion(t *testing.T) {
	ctx := context.Background()
	deleteErr := errors.New("shared storage unavailable")
	remote := &sharedPruneProbe{err: deleteErr}
	f := newFixture(t, Config{ObjectStorage: remote})
	const key = "artifacts/1/1/artifact-test"
	old := time.Now().AddDate(0, 0, -30).UTC().Format(time.RFC3339Nano)
	f.exec(t, `PRAGMA foreign_keys = OFF`)
	f.exec(t, `INSERT INTO ci_artifacts (id, pipeline_id, job_id, name, size_bytes, storage_path, created_at)
		VALUES (1, 1, 1, 'fixture', 3, ?, ?)`, objectstore.RemotePrefix+key, old)
	f.exec(t, `PRAGMA foreign_keys = ON`)
	candidates, err := f.st.ListOldArtifacts(ctx, time.Now().AddDate(0, 0, -7))
	if err != nil || len(candidates) != 1 {
		t.Fatalf("list old artifacts: %v, %v", candidates, err)
	}
	if n, err := f.w.pruneArtifactFiles(ctx, candidates); n != 0 || !errors.Is(err, deleteErr) || remote.key != key {
		t.Fatalf("failed deletion: removed=%d key=%q err=%v", n, remote.key, err)
	}
	if _, err := f.st.GetArtifact(ctx, 1); err != nil {
		t.Fatalf("metadata removed after a failed deletion: %v", err)
	}
	remote.err = nil
	if n, err := f.w.pruneArtifactFiles(ctx, candidates); n != 1 || err != nil {
		t.Fatalf("retry deletion: removed=%d err=%v", n, err)
	}
	if _, err := f.st.GetArtifact(ctx, 1); !errors.Is(err, sql.ErrNoRows) {
		t.Fatalf("metadata lookup after deletion: %v", err)
	}
}

func TestReleaseAssetDeletionRetriesAfterRepositoryPurge(t *testing.T) {
	ctx := t.Context()
	remote := &sharedPruneProbe{err: errors.New("storage unavailable")}
	f := newFixture(t, Config{ObjectStorage: remote})
	release, err := f.st.CreateRelease(ctx, f.repo.ID, f.alice.ID, "v1", "v1", "", false, false)
	if err != nil {
		t.Fatal(err)
	}
	localKey := fmt.Sprintf("%d/asset-local", release.ID)
	local := filepath.Join(f.dir, "release-assets", filepath.FromSlash(localKey))
	if err := os.MkdirAll(filepath.Dir(local), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(local, []byte("local"), 0o600); err != nil {
		t.Fatal(err)
	}
	sharedKey := fmt.Sprintf("release-assets/%d/asset-shared", release.ID)
	for _, location := range []string{localKey, objectstore.RemotePrefix + sharedKey} {
		if _, err := f.st.AddReleaseAsset(ctx, release.ID, location, "text/plain", location, 5); err != nil {
			t.Fatal(err)
		}
	}
	if err := f.st.HardDeleteRepo(ctx, f.repo.ID); err != nil {
		t.Fatal(err)
	}
	now := time.Now()
	f.w.pruneDeletedReleaseAssets(ctx, now)
	if remote.key != sharedKey || exists(local) {
		t.Fatalf("cleanup: attempted %q, local file still exists: %v", remote.key, exists(local))
	}
	queued, err := f.st.DueReleaseAssetDeletions(ctx, now.Add(time.Hour))
	if err != nil || len(queued) != 1 || queued[0].StoragePath != objectstore.RemotePrefix+sharedKey {
		t.Fatalf("retry queue: %v, %v", queued, err)
	}
	remote.err = nil
	f.w.pruneDeletedReleaseAssets(ctx, now.Add(time.Hour))
	queued, err = f.st.DueReleaseAssetDeletions(ctx, now.Add(2*time.Hour))
	if err != nil || len(queued) != 0 {
		t.Fatalf("queue after retry: %v, %v", queued, err)
	}
}

func TestCacheRetentionCleansLocalBlobsAndRetriesRemoteDeletions(t *testing.T) {
	ctx := t.Context()
	remote := &sharedPruneProbe{err: errors.New("storage unavailable")}
	f := newFixture(t, Config{ObjectStorage: remote, CacheRetainDays: 2})
	local := func(filename string) string {
		t.Helper()
		location := fmt.Sprintf("ci-cache/%d/%s.blob", f.repo.ID, filename)
		full := filepath.Join(f.dir, filepath.FromSlash(location))
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte("cache"), 0o600); err != nil {
			t.Fatal(err)
		}
		return location
	}
	save := func(key, location string) *store.CIBlobCache {
		t.Helper()
		c, err := f.st.CreateCache(ctx, store.CIBlobCache{
			RepoID: f.repo.ID, CacheKey: key, VersionHash: "version", BlobPath: location, BlobSize: 5,
		})
		if err != nil {
			t.Fatal(err)
		}
		return c
	}
	old := local("old")
	current := local("current")
	staged := local("unfinished")
	remoteKey := fmt.Sprintf("ci-cache/%d/expired.blob", f.repo.ID)
	save("toolchain", old)
	live := save("toolchain", current)
	expired := save("dependencies", objectstore.RemotePrefix+remoteKey)
	if err := f.st.StageCacheBlob(ctx, f.repo.ID, staged); err != nil {
		t.Fatal(err)
	}
	now := time.Now()
	f.exec(t, `UPDATE ci_cache SET last_used_at = ? WHERE id = ?`, now.AddDate(0, 0, -3).UTC().Format(time.RFC3339Nano), expired.ID)
	f.w.pruneCache(ctx, now)
	for location, want := range map[string]bool{old: false, current: true, staged: true} {
		if got := exists(filepath.Join(f.dir, filepath.FromSlash(location))); got != want {
			t.Errorf("cache blob %q exists = %v, want %v", location, got, want)
		}
	}
	if remote.key != remoteKey {
		t.Fatalf("remote deletion key = %q, want %q", remote.key, remoteKey)
	}
	if _, err := f.st.GetCacheByID(ctx, expired.ID); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("expired cache lookup: %v", err)
	}
	if got, err := f.st.GetCacheByID(ctx, live.ID); err != nil || got.BlobPath != current {
		t.Fatalf("live cache = %+v, %v", got, err)
	}
	remote.err = nil
	f.w.pruneCache(ctx, now.Add(2*time.Hour))
	pending, err := f.st.DueCacheBlobDeletions(ctx, now.Add(3*time.Hour))
	if err != nil || len(pending) != 0 || exists(filepath.Join(f.dir, filepath.FromSlash(staged))) {
		t.Fatalf("cache cleanup after retry: pending=%+v err=%v", pending, err)
	}
}

// ---------------- trash purge ----------------

func TestTrashPurge(t *testing.T) {
	f := newFixture(t, Config{TrashRetainDays: 7})
	ctx := context.Background()
	old := time.Now().AddDate(0, 0, -30).UTC().Format(time.RFC3339Nano)

	// alice/app: trashed long ago → row + disk gone.
	appDir := f.git.Path("alice", "app")
	if err := f.st.SoftDeleteRepo(ctx, f.repo.ID); err != nil {
		t.Fatal(err)
	}
	f.exec(t, `UPDATE repos SET deleted_at = ? WHERE id = ?`, old, f.repo.ID)

	// alice/keep: trashed yesterday → survives.
	keepID, _ := f.st.CreateRepo(ctx, f.alice.ID, "keep", "", false)
	_ = f.git.Init("alice", "keep", "main")
	_ = f.st.SoftDeleteRepo(ctx, keepID)

	// A repo row whose name escapes reposDir must not drive RemoveAll.
	victim := filepath.Join(f.dir, "victim.git")
	if err := os.MkdirAll(victim, 0o755); err != nil {
		t.Fatal(err)
	}
	_ = os.WriteFile(filepath.Join(victim, "precious"), []byte("x"), 0o644)
	evilID, err := f.st.CreateRepo(ctx, f.alice.ID, "../../victim", "", false)
	if err != nil {
		t.Fatal(err)
	}
	f.exec(t, `UPDATE repos SET deleted_at = ? WHERE id = ?`, old, evilID)

	f.w.runTrashPurgeIfDue(ctx)

	if exists(appDir) {
		t.Fatal("purged repo still on disk")
	}
	if _, err := f.st.GetRepoByID(ctx, f.repo.ID); err == nil {
		t.Fatal("purged repo row still present")
	}
	if !exists(f.git.Path("alice", "keep")) {
		t.Fatal("repo inside retention window was removed")
	}
	if _, err := f.st.GetRepoByID(ctx, keepID); err != nil {
		t.Fatal("repo inside retention window lost its row")
	}
	if !exists(filepath.Join(victim, "precious")) {
		t.Fatal("path traversal: trash purge deleted a directory outside reposDir")
	}
	if j := f.lastJob(t, "trash_purge"); j.Status != "ok" || !strings.Contains(j.Notes, "1 on-disk repos") {
		t.Fatalf("trash_purge: %+v", j)
	}
}

func TestRepoDirUnder(t *testing.T) {
	ok := [][2]string{{"alice", "app"}, {"org", "my.repo"}, {"a", "..b"}, {"a/b", "c"}}
	for _, c := range ok {
		p, good := repoDirUnder("/r", c[0], c[1])
		if !good || p != filepath.Join("/r", c[0], c[1]+".git") {
			t.Errorf("%v rejected", c)
		}
	}
	bad := [][2]string{{"", "x"}, {"x", ""}, {"..", "x"}, {".", "x"}, {"x", ".."}, {"a/../b", "c"}, {"a//b", "c"}, {"a", "../../etc"}, {`a\b`, "c"}}
	for _, c := range bad {
		if _, good := repoDirUnder("/r", c[0], c[1]); good {
			t.Errorf("%v accepted", c)
		}
	}
}

// ---------------- repo size ----------------

func TestRepoSizeRefresh(t *testing.T) {
	f := newFixture(t, Config{})
	ctx := context.Background()
	f.w.runRepoSizeRefreshIfDue(ctx)
	sz, err := f.st.GetRepoSize(ctx, f.repo.ID)
	if err != nil {
		t.Fatal(err)
	}
	want, _ := gitsvc.RepositoryStorageBytes(f.git.Path("alice", "app"))
	if sz == 0 || sz != want {
		t.Fatalf("repo size = %d, want %d", sz, want)
	}
	if j := f.lastJob(t, "repo_size"); j.ItemsActed != 1 {
		t.Fatalf("repo_size: %+v", j)
	}
}

// ---------------- fsck ----------------

func waitFsck(t *testing.T, f *fixture, repoID int64) (ok bool, msg string) {
	t.Helper()
	deadline := time.Now().Add(20 * time.Second)
	for time.Now().Before(deadline) {
		var okInt int
		err := f.st.DB().QueryRow(`SELECT last_fsck_ok, last_fsck_msg FROM repo_health WHERE repo_id = ?`, repoID).Scan(&okInt, &msg)
		if err == nil {
			return okInt == 1, msg
		}
		time.Sleep(20 * time.Millisecond)
	}
	t.Fatal("fsck never recorded")
	return false, ""
}

func TestFsckLoop(t *testing.T) {
	if _, err := exec.LookPath("git"); err != nil {
		t.Skip("git not installed")
	}
	f := newFixture(t, Config{TickInterval: time.Hour})
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	f.w.Start(ctx)
	defer f.w.Stop()

	f.w.QueueFsck(f.repo.ID)
	if ok, msg := waitFsck(t, f, f.repo.ID); !ok {
		t.Fatalf("healthy repo failed fsck: %s", msg)
	}

	// Corrupt a second repo by deleting its object store.
	brokenID, _ := f.st.CreateRepo(ctx, f.alice.ID, "broken", "", false)
	_ = f.git.Init("alice", "broken", "main")
	if _, err := f.git.InitFirstCommit("alice", "broken", "main", "a.txt", "a", "A", "a@x", "c"); err != nil {
		t.Fatal(err)
	}
	if err := os.RemoveAll(filepath.Join(f.git.Path("alice", "broken"), "objects")); err != nil {
		t.Fatal(err)
	}
	f.w.QueueFsck(brokenID)
	if ok, _ := waitFsck(t, f, brokenID); ok {
		t.Fatal("corrupt repo passed fsck")
	}
	unhealthy, err := f.st.ListUnhealthyRepos(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if len(unhealthy) != 1 || unhealthy[0]["name"] != "broken" {
		t.Fatalf("unhealthy list: %v", unhealthy)
	}

	// Unknown repo IDs are ignored.
	f.w.fsckOne(ctx, 999999)
}

func TestQueueFsck_NonBlockingUnderConcurrency(t *testing.T) {
	f := newFixture(t, Config{})
	var wg sync.WaitGroup
	done := make(chan struct{})
	go func() {
		for i := 0; i < 16; i++ {
			wg.Add(1)
			go func(i int) {
				defer wg.Done()
				for j := 0; j < 50; j++ {
					f.w.QueueFsck(int64(i*100 + j))
				}
			}(i)
		}
		wg.Wait()
		close(done)
	}()
	select {
	case <-done:
	case <-time.After(10 * time.Second):
		t.Fatal("QueueFsck blocked with no consumer")
	}
	if n := len(f.w.fsckCh); n != cap(f.w.fsckCh) {
		t.Fatalf("queue len %d, want full (%d)", n, cap(f.w.fsckCh))
	}
}

// Concurrent runOnce passes (startup kick + tick overlapping) must not race
// or corrupt state; every job kind still records a run.
func TestConcurrentRunOnce(t *testing.T) {
	f := newFixture(t, Config{})
	for i := 0; i < 5; i++ {
		f.putBlob(t, fmt.Sprintf("c-%d", i), 48*time.Hour)
	}
	var wg sync.WaitGroup
	for i := 0; i < 4; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			f.w.runOnce(context.Background())
		}()
	}
	wg.Wait()
	for _, k := range []string{"orphan_gc", "log_prune", "artifact_prune", "trash_purge", "repo_size", "scrub"} {
		if f.jobCount(t, k) == 0 {
			t.Errorf("job %s never ran", k)
		}
	}
	var left int
	_ = f.st.DB().QueryRow(`SELECT COUNT(*) FROM package_blobs`).Scan(&left)
	if left != 0 {
		t.Fatalf("%d orphan blobs left after concurrent GC", left)
	}
}

func TestStartStopWaitsForInitialPass(t *testing.T) {
	f := newFixture(t, Config{TickInterval: time.Hour})
	f.w.Start(context.Background())
	f.w.Stop()
	// After Stop returns, the boot-time pass must have finished; closing the
	// store now (t.Cleanup) must not race with it. Every boot job is recorded.
	for _, k := range []string{"orphan_gc", "trash_purge", "repo_size", "scrub"} {
		if f.jobCount(t, k) != 1 {
			t.Errorf("boot pass did not complete %s before Stop returned", k)
		}
	}
}

func TestStopViaContextCancel(t *testing.T) {
	f := newFixture(t, Config{TickInterval: 10 * time.Millisecond})
	ctx, cancel := context.WithCancel(context.Background())
	f.w.Start(ctx)
	time.Sleep(50 * time.Millisecond)
	cancel()
	done := make(chan struct{})
	go func() { f.w.wg.Wait(); close(done) }()
	select {
	case <-done:
	case <-time.After(10 * time.Second):
		t.Fatal("worker goroutines did not exit on ctx cancel")
	}
}

// ---------------- backup mirror ----------------

func TestBackupMirror(t *testing.T) {
	if _, err := exec.LookPath("rsync"); err != nil {
		t.Skip("rsync not installed")
	}
	dst := t.TempDir()
	targets := []string{"rsync:" + dst, "ftp:nowhere"}
	_, awsErr := exec.LookPath("aws")
	if awsErr != nil {
		targets = append(targets, "s3:bucket/prefix") // must fail fast without network
	}
	f := newFixture(t, Config{BackupTargets: targets})
	ctx := context.Background()

	older := filepath.Join(f.backupDir, "forged-20250101.tar.gz")
	newer := filepath.Join(f.backupDir, "forged-20250102.tar.gz")
	_ = os.WriteFile(older, []byte("old"), 0o600)
	_ = os.WriteFile(newer, []byte("newest backup"), 0o600)
	_ = os.WriteFile(filepath.Join(f.backupDir, "unrelated.txt"), []byte("x"), 0o600)
	sidecar := filepath.Join(f.backupDir, "forged-20250102.tar.gz.pgdump")
	_ = os.WriteFile(sidecar, []byte("standalone database dump"), 0o600)
	future := time.Now().Add(time.Minute)
	_ = os.Chtimes(sidecar, future, future)
	past := time.Now().Add(-time.Hour)
	_ = os.Chtimes(older, past, past)

	f.w.runBackupMirrorIfDue(ctx)

	got, err := os.ReadFile(filepath.Join(dst, filepath.Base(newer)))
	if err != nil || string(got) != "newest backup" {
		t.Fatalf("newest backup not mirrored: %q %v", got, err)
	}
	if exists(filepath.Join(dst, filepath.Base(older))) {
		t.Fatal("older backup mirrored")
	}
	if exists(filepath.Join(dst, filepath.Base(sidecar))) {
		t.Fatal("standalone dump mirrored as a complete archive")
	}
	runs, err := f.st.ListMirrorRuns(ctx, 10)
	if err != nil {
		t.Fatal(err)
	}
	status := map[string]string{}
	for _, r := range runs {
		status[r["target"].(string)] = r["status"].(string) + " " + r["notes"].(string)
	}
	if !strings.HasPrefix(status["rsync:"+dst], "ok") {
		t.Errorf("rsync run: %q", status["rsync:"+dst])
	}
	if !strings.Contains(status["ftp:nowhere"], "unsupported target scheme") {
		t.Errorf("ftp run: %q", status["ftp:nowhere"])
	}
	if awsErr != nil && !strings.Contains(status["s3:bucket/prefix"], "aws CLI not found") {
		t.Errorf("s3 run: %q", status["s3:bucket/prefix"])
	}
	firstPass := len(runs)
	f.w.runBackupMirrorIfDue(ctx)
	runs, err = f.st.ListMirrorRuns(ctx, 10)
	if err != nil || len(runs) != firstPass {
		t.Fatalf("mirror repeated a successful transfer or retried a recent failure: %v %v", runs, err)
	}
}

func TestBackupMirror_FailureBumpsMetric(t *testing.T) {
	f := newFixture(t, Config{BackupTargets: []string{"ftp:nowhere"}})
	src := filepath.Join(f.backupDir, "forged-20250102.tar.gz")
	_ = os.WriteFile(src, []byte("x"), 0o600)
	before := metrics.BackupMirrorFailedTotal()
	f.w.mirrorOnce(context.Background(), "ftp:nowhere", src)
	if got := metrics.BackupMirrorFailedTotal(); got != before+1 {
		t.Fatalf("forged_backup_mirror_failed_total = %d, want %d", got, before+1)
	}
}

func TestBackupMirror_NoTargetsOrNoBackups(t *testing.T) {
	f := newFixture(t, Config{})
	f.w.runBackupMirrorIfDue(context.Background())
	if n := f.jobCount(t, "backup_mirror"); n != 0 {
		t.Fatal("mirror ran without targets")
	}
	f = newFixture(t, Config{BackupTargets: []string{"rsync:" + t.TempDir()}})
	f.w.runBackupMirrorIfDue(context.Background())
	runs, _ := f.st.ListMirrorRuns(context.Background(), 10)
	if len(runs) != 0 {
		t.Fatalf("mirror attempted with no backup files: %v", runs)
	}
}

// ---------------- helpers ----------------

func TestDirSizeAndTruncate(t *testing.T) {
	d := t.TempDir()
	_ = os.MkdirAll(filepath.Join(d, "sub"), 0o755)
	_ = os.WriteFile(filepath.Join(d, "a"), make([]byte, 10), 0o644)
	_ = os.WriteFile(filepath.Join(d, "sub", "b"), make([]byte, 5), 0o644)
	if n, err := gitsvc.RepositoryStorageBytes(d); err != nil || n != 15 {
		t.Fatalf("dirSize = %d, %v", n, err)
	}
	if n, err := gitsvc.RepositoryStorageBytes(filepath.Join(d, "missing")); n != 0 || !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("missing dir size %d", n)
	}
	if truncate("abc", 5) != "abc" || truncate("abcdef", 3) != "abc…" {
		t.Fatal("truncate")
	}
}
