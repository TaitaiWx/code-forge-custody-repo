package store

import (
	"errors"
	"fmt"
	"testing"
	"time"
)

func TestMigration_CICacheInvalidatesAmbiguousLegacyPayloads(t *testing.T) {
	st, _ := openTestDB(t)
	seedSchemaBefore(t, st, 43)
	ctx := t.Context()
	owner, err := st.CreateUser(ctx, "legacy-cache-owner", "legacy-cache@example.test", "forgedtest1234", false)
	if err != nil {
		t.Fatal(err)
	}
	repoID, err := st.CreateRepo(ctx, owner, "project", "", true)
	if err != nil {
		t.Fatal(err)
	}
	shared := fmt.Sprintf("ci-cache/%d/legacy-shared.blob", repoID)
	unique := fmt.Sprintf("ci-cache/%d/legacy-unique.blob", repoID)
	for i, location := range []string{shared, shared, unique} {
		stamp := nowUTC()
		_, err := st.DB().ExecContext(ctx, `INSERT INTO ci_cache
			(repo_id, cache_key, version_hash, blob_path, blob_size, sha256, created_at, last_used_at)
			VALUES (?, ?, 'version', ?, 42, 'digest', ?, ?)`, repoID, fmt.Sprint(i), location, stamp, stamp)
		if err != nil {
			t.Fatal(err)
		}
	}
	if err := st.Migrate(ctx); err != nil {
		t.Fatal(err)
	}
	caches, err := st.ListCacheLRU(ctx, repoID, 5)
	if err != nil || len(caches) != 1 || caches[0].BlobPath != unique {
		t.Fatalf("legacy cache after migration = %+v, %v", caches, err)
	}
	assertDeletion := func(location string) {
		t.Helper()
		queued, err := st.DueCacheBlobDeletions(ctx, time.Now())
		if err != nil || len(queued) != 1 || queued[0].Location != location || queued[0].RepoID != repoID {
			t.Fatalf("pending cache deletion = %+v, %v", queued, err)
		}
	}
	assertDeletion(shared)
	if err := st.FinishCacheBlobDeletion(ctx, shared); err != nil {
		t.Fatal(err)
	}
	if err := st.HardDeleteRepo(ctx, repoID); err != nil {
		t.Fatal(err)
	}
	assertDeletion(unique)
	if _, err := st.GetCacheByID(ctx, caches[0].ID); !errors.Is(err, ErrNotFound) {
		t.Fatalf("cache after repository purge: %v", err)
	}
}
