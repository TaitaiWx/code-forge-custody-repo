package store

import (
	"context"
	"strings"
	"testing"
)

// Registry blob + package version CRUD. These tables back the
// container/npm/maven registry: blob refcounting prevents over-deletion,
// upload state machine tracks chunked PUTs.

// ---------------- HasBlob / UpsertBlob ----------------

func TestUpsertBlob_FirstInsertCreatesRow(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	digest := "sha256:" + strings.Repeat("a", 64)
	if err := st.UpsertBlob(ctx, digest, 1024, "application/octet-stream"); err != nil {
		t.Fatalf("upsert: %v", err)
	}
	size, ok, err := st.HasBlob(ctx, digest)
	if err != nil {
		t.Fatalf("has: %v", err)
	}
	if !ok {
		t.Fatal("HasBlob returned false for an inserted digest")
	}
	if size != 1024 {
		t.Errorf("size: want 1024, got %d", size)
	}
}

// Upsert again with same digest must bump refcount, not duplicate.
func TestUpsertBlob_BumpsRefcountOnConflict(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	digest := "sha256:" + strings.Repeat("b", 64)
	st.UpsertBlob(ctx, digest, 999, "ct")
	st.UpsertBlob(ctx, digest, 999, "ct")
	st.UpsertBlob(ctx, digest, 999, "ct")

	// refcount=3 isn't surfaced by HasBlob, but we can at least verify
	// HasBlob still reports the blob (i.e. UpsertBlob didn't accidentally
	// delete the row on conflict).
	_, ok, _ := st.HasBlob(ctx, digest)
	if !ok {
		t.Error("after 3 upserts: HasBlob false")
	}
}

func TestHasBlob_MissingDigestReturnsFalse(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	_, ok, err := st.HasBlob(context.Background(), "sha256:"+strings.Repeat("z", 64))
	if err != nil {
		t.Fatalf("has: %v", err)
	}
	if ok {
		t.Error("HasBlob returned true for nonexistent digest")
	}
}

// ---------------- StartUpload / SetUploadSize / FinishUpload ----------------

func TestStartUpload_ReturnsUUID(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	uuid, err := st.StartUpload(ctx, "container", uid, 0)
	if err != nil {
		t.Fatalf("start: %v", err)
	}
	if uuid == "" {
		t.Error("returned UUID is empty")
	}
	// Two consecutive StartUpload should return distinct UUIDs.
	uuid2, _ := st.StartUpload(ctx, "container", uid, 0)
	if uuid == uuid2 {
		t.Errorf("two uploads got the same UUID: %s", uuid)
	}
}

func TestSetUploadSize_DoesNotErrorOnUnknownUUID(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	// SetUploadSize on a nonexistent UUID is a no-op SQL UPDATE — must
	// not crash, must not error. The caller is the chunked-PUT handler;
	// a misordered request from a confused client shouldn't 5xx.
	if err := st.SetUploadSize(context.Background(), "fake-uuid", 100); err != nil {
		t.Errorf("SetUploadSize(unknown): %v", err)
	}
}

func TestFinishUpload_RemovesRow(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	uuid, _ := st.StartUpload(ctx, "container", uid, 0)
	if err := st.FinishUpload(ctx, uuid); err != nil {
		t.Fatalf("finish: %v", err)
	}
	// Re-finishing the same UUID is harmless (already deleted).
	if err := st.FinishUpload(ctx, uuid); err != nil {
		t.Errorf("idempotent re-finish: %v", err)
	}
}

func TestSetUploadSize_RecordsTheTotal(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	uuid, _ := st.StartUpload(ctx, "container", uid, 0)

	for _, size := range []int64{100, 175, 325} {
		if err := st.SetUploadSize(ctx, uuid, size); err != nil {
			t.Fatal(err)
		}
	}
	var size int64
	if err := st.DB().QueryRowContext(ctx, `SELECT bytes_written FROM package_uploads WHERE uuid = ?`, uuid).Scan(&size); err != nil || size != 325 {
		t.Fatalf("persisted upload size = %d, err = %v", size, err)
	}

}

// ---------------- Package versions ----------------

func TestUpsertPackageVersion_AndGetByVersion(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	pkg, _ := st.UpsertPackage(ctx, uid, "alice", "npm", "", "my-lib")

	v, err := st.UpsertPackageVersion(ctx, pkg.ID, "1.0.0", "sha256:abc", `{}`, 512, uid)
	if err != nil {
		t.Fatalf("upsert version: %v", err)
	}
	if v.Version != "1.0.0" {
		t.Errorf("version field: %q", v.Version)
	}

	got, err := st.GetPackageVersion(ctx, pkg.ID, "1.0.0")
	if err != nil {
		t.Fatalf("get: %v", err)
	}
	if got.Digest != "sha256:abc" {
		t.Errorf("digest: %q", got.Digest)
	}
}

func TestListPackageVersions_OrderedAndScoped(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	pkgA, _ := st.UpsertPackage(ctx, uid, "alice", "npm", "", "lib-a")
	pkgB, _ := st.UpsertPackage(ctx, uid, "alice", "npm", "", "lib-b")

	st.UpsertPackageVersion(ctx, pkgA.ID, "1.0.0", "shaA1", "{}", 1, uid)
	st.UpsertPackageVersion(ctx, pkgA.ID, "1.1.0", "shaA2", "{}", 1, uid)
	st.UpsertPackageVersion(ctx, pkgB.ID, "2.0.0", "shaB1", "{}", 1, uid)

	aVers, _ := st.ListPackageVersions(ctx, pkgA.ID)
	if len(aVers) != 2 {
		t.Errorf("pkgA versions: want 2, got %d", len(aVers))
	}
	bVers, _ := st.ListPackageVersions(ctx, pkgB.ID)
	if len(bVers) != 1 {
		t.Errorf("pkgB versions: want 1, got %d", len(bVers))
	}
}

func TestDeletePackageVersion_Removes(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	pkg, _ := st.UpsertPackage(ctx, uid, "alice", "npm", "", "lib")
	st.UpsertPackageVersion(ctx, pkg.ID, "1.0.0", "sha", "{}", 1, uid)
	if err := st.DeletePackageVersion(ctx, pkg.ID, "1.0.0"); err != nil {
		t.Fatalf("delete: %v", err)
	}
	vers, _ := st.ListPackageVersions(ctx, pkg.ID)
	if len(vers) != 0 {
		t.Errorf("after delete: %d versions remain", len(vers))
	}
}

// Cross-package isolation: deleting v1 on pkgA must NOT touch pkgB.
func TestDeletePackageVersion_PerPackageIsolation(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	pkgA, _ := st.UpsertPackage(ctx, uid, "alice", "npm", "", "a")
	pkgB, _ := st.UpsertPackage(ctx, uid, "alice", "npm", "", "b")
	// Same version string in both packages.
	st.UpsertPackageVersion(ctx, pkgA.ID, "1.0.0", "shaA", "{}", 1, uid)
	st.UpsertPackageVersion(ctx, pkgB.ID, "1.0.0", "shaB", "{}", 1, uid)

	st.DeletePackageVersion(ctx, pkgA.ID, "1.0.0")

	bVers, _ := st.ListPackageVersions(ctx, pkgB.ID)
	if len(bVers) != 1 {
		t.Errorf("pkgB version deleted via pkgA scope — isolation broken")
	}
}

// ---------------- FindUserByRegistryToken ----------------

func TestFindUserByRegistryToken_RoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	secret, _, err := st.CreateRegistryToken(ctx, uid, "ci", "")
	if err != nil {
		t.Fatalf("create token: %v", err)
	}

	got, _, err := st.FindUserByRegistryToken(ctx, secret)
	if err != nil {
		t.Fatalf("find: %v", err)
	}
	if got == nil {
		t.Fatal("nil user from valid token")
	}
	if got.ID != uid {
		t.Errorf("wrong user: want %d, got %d", uid, got.ID)
	}
}

func TestFindUserByRegistryToken_GarbageReturnsError(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	_, _, err := st.FindUserByRegistryToken(context.Background(), "totally-not-real")
	if err == nil {
		t.Error("garbage token returned no error")
	}
}
