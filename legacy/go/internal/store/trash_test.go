package store

import (
	"context"
	"errors"
	"testing"
	"time"
)

// Round 25 batch 4: direct UT for trash.go primitives — soft-delete /
// restore / hard-delete for repos+packages+users, listTrash, quota
// usage, storage-job lifecycle. These functions back the admin "Trash"
// view, the destructive-delete path that 30-200 person teams rely on
// to recover from "intern dropped the wrong repo", and the per-user
// disk quota enforcement.

// ---------------- SoftDeleteRepo / RestoreRepo / HardDeleteRepo ----------------

func TestActiveRepoGuardSerializesSoftDeletion(t *testing.T) {
	st := newTestStore(t)
	ctx := t.Context()
	owner := seedUser(t, st, "guarded-owner")
	repo, err := st.CreateRepo(ctx, owner, "fork", "", false)
	if err != nil {
		t.Fatal(err)
	}
	publicationCtx, cancelPublication := context.WithCancel(ctx)
	defer cancelPublication()
	if err := st.WithActiveRepo(publicationCtx, repo, "guarded-owner", "fork", func() error {
		cancelPublication()
		deleteCtx, stopDelete := context.WithTimeout(ctx, 150*time.Millisecond)
		defer stopDelete()
		if err := st.SoftDeleteRepo(deleteCtx, repo); !errors.Is(err, context.DeadlineExceeded) {
			t.Errorf("soft deletion during publication returned %v, want context deadline", err)
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	if err := st.SoftDeleteRepo(ctx, repo); err != nil {
		t.Fatal(err)
	}
	if err := st.WithActiveRepo(ctx, repo, "guarded-owner", "fork", func() error {
		t.Error("publication ran after the source repository was deleted")
		return nil
	}); !errors.Is(err, ErrNotFound) {
		t.Fatalf("guard for deleted fork = %v, want repo not found", err)
	}
}

func TestSoftDeleteRepo_HidesFromList(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "rep", "", false)

	if err := st.SoftDeleteRepo(ctx, rid); err != nil {
		t.Fatalf("soft delete: %v", err)
	}
	if !st.IsRepoDeleted(ctx, rid) {
		t.Error("IsRepoDeleted false after SoftDeleteRepo")
	}
}

func TestRestoreRepo_RoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "rep", "", false)

	st.SoftDeleteRepo(ctx, rid)
	if err := st.RestoreRepo(ctx, rid); err != nil {
		t.Fatalf("restore: %v", err)
	}
	if st.IsRepoDeleted(ctx, rid) {
		t.Error("still deleted after restore")
	}
}

func TestRestoreRepo_NotInTrashErrors(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "rep", "", false)
	// Repo not in trash → restore should error.
	err := st.RestoreRepo(ctx, rid)
	if !errors.Is(err, ErrNotFound) {
		t.Errorf("expected ErrNotFound, got %v", err)
	}
}

func TestHardDeleteRepo_RowGone(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "rep", "", false)

	if err := st.HardDeleteRepo(ctx, rid); err != nil {
		t.Fatalf("hard delete: %v", err)
	}
	_, err := st.GetRepoByID(ctx, rid)
	if err == nil {
		t.Error("repo still readable after hard delete")
	}
}

func TestIsRepoDeleted_UnknownReturnsFalse(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	// Unknown repo id: scan errors → returns false (not panic).
	if st.IsRepoDeleted(context.Background(), 999999) {
		t.Error("unknown repo reported as deleted")
	}
}

// ---------------- SoftDeletePackage + Restore ----------------

func TestRestorePackage_NotInTrashErrors(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	pkg, _ := st.UpsertPackage(ctx, uid, "alice", "npm", "", "mypkg")

	// RestorePackage on non-deleted → ErrNotFound.
	err := st.RestorePackage(ctx, pkg.ID)
	if !errors.Is(err, ErrNotFound) {
		t.Errorf("expected ErrNotFound, got %v", err)
	}
}

func TestSoftDeletePackage_ThenRestore(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	pkg, _ := st.UpsertPackage(ctx, uid, "alice", "npm", "", "mypkg")

	if err := st.SoftDeletePackage(ctx, pkg.ID); err != nil {
		t.Fatalf("soft delete: %v", err)
	}
	if err := st.RestorePackage(ctx, pkg.ID); err != nil {
		t.Fatalf("restore: %v", err)
	}
}

func TestHardDeletePackage_NoError(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	pkg, _ := st.UpsertPackage(ctx, uid, "alice", "npm", "", "mypkg")

	if err := st.HardDeletePackage(ctx, pkg.ID); err != nil {
		t.Errorf("hard delete: %v", err)
	}
}

// ---------------- SoftDeleteUser cascade ----------------

func TestSoftDeleteUser_CascadesToRepos(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "cascade", "", false)

	if err := st.SoftDeleteUser(ctx, uid); err != nil {
		t.Fatalf("soft delete user: %v", err)
	}
	// User's repo should also be soft-deleted.
	if !st.IsRepoDeleted(ctx, rid) {
		t.Error("user's repo not soft-deleted as cascade")
	}
}

func TestPurgeTrashPreservesOrganizationRepositoriesOfExpiredAccounts(t *testing.T) {
	st := newTestStore(t)
	ctx := t.Context()
	user, err := st.CreateUser(ctx, "founder", "founder@example.test", "forgedtest1234", false)
	if err != nil {
		t.Fatal(err)
	}
	org, err := st.CreateOrg(ctx, "project-org", "", user)
	if err != nil {
		t.Fatal(err)
	}
	repo, err := st.CreateRepoInOrg(ctx, user, org.ID, "shared", "", true)
	if err != nil {
		t.Fatal(err)
	}
	if err := st.SoftDeleteUser(ctx, user); err != nil {
		t.Fatal(err)
	}
	if st.IsRepoDeleted(ctx, repo) {
		t.Fatal("disabling the founder trashed an organization repository")
	}
	counts, err := st.PurgeTrash(ctx, time.Now().AddDate(0, 0, 35))
	if err != nil || counts["users"] != 1 {
		t.Fatalf("expire account = %v, %v", counts, err)
	}
	if got, err := st.GetRepoByID(ctx, repo); err != nil || got.OrgID == nil || *got.OrgID != org.ID || st.IsRepoDeleted(ctx, repo) {
		t.Fatalf("organization repository after purge = %+v, %v", got, err)
	}
	if err := st.RestoreUser(ctx, user); !errors.Is(err, ErrNotFound) {
		t.Fatalf("restore expired account = %v", err)
	}
}

func TestRestoreUser_NotInTrashErrors(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	err := st.RestoreUser(ctx, uid)
	if !errors.Is(err, ErrNotFound) {
		t.Errorf("expected ErrNotFound, got %v", err)
	}
}

func TestRestoreUser_RoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	st.SoftDeleteUser(ctx, uid)
	if err := st.RestoreUser(ctx, uid); err != nil {
		t.Errorf("restore user: %v", err)
	}
}

// ---------------- ListTrash ----------------

func TestListTrash_EmptyByDefault(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	items, err := st.ListTrash(context.Background(), 30)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(items) != 0 {
		t.Errorf("fresh store has trash: %v", items)
	}
}

func TestListTrash_IncludesSoftDeletedRepo(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "deleted-one", "", false)
	st.SoftDeleteRepo(ctx, rid)

	items, _ := st.ListTrash(ctx, 30)
	var found bool
	for _, it := range items {
		if it.Kind == "repo" && it.Name == "deleted-one" {
			found = true
			break
		}
	}
	if !found {
		t.Errorf("trash missing soft-deleted repo: %+v", items)
	}
}

func TestListTrash_IncludesSoftDeletedUser(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "gone", "g@x", "gonepass12345", false)
	st.SoftDeleteUser(ctx, uid)

	items, _ := st.ListTrash(ctx, 30)
	var found bool
	for _, it := range items {
		if it.Kind == "user" && it.Name == "gone" {
			found = true
			break
		}
	}
	if !found {
		t.Errorf("trash missing soft-deleted user: %+v", items)
	}
}

func TestListTrash_RetainDefaultIs30(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	// retainDays <= 0 should not crash (defaults to 30).
	if _, err := st.ListTrash(context.Background(), 0); err != nil {
		t.Errorf("retainDays=0: %v", err)
	}
	if _, err := st.ListTrash(context.Background(), -5); err != nil {
		t.Errorf("retainDays=-5: %v", err)
	}
}

// ---------------- UpdateRepoSize / GetRepoSize ----------------

func TestUpdateAndGetRepoSize(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "sized", "", false)

	if err := st.UpdateRepoSize(ctx, rid, 123456); err != nil {
		t.Fatalf("update size: %v", err)
	}
	sz, err := st.GetRepoSize(ctx, rid)
	if err != nil {
		t.Fatalf("get size: %v", err)
	}
	if sz != 123456 {
		t.Errorf("size: got %d, want 123456", sz)
	}
}

func TestGetRepoSize_UnknownReturnsNotFound(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	_, err := st.GetRepoSize(context.Background(), 999999)
	if !errors.Is(err, ErrNotFound) {
		t.Errorf("expected ErrNotFound, got %v", err)
	}
}

// ---------------- Quota ----------------

func TestSetUserQuota_ReflectsInUsage(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)

	if err := st.SetUserQuota(ctx, uid, 1_000_000); err != nil {
		t.Fatalf("set quota: %v", err)
	}
	_, limit, err := st.UserQuotaUsage(ctx, uid)
	if err != nil {
		t.Fatalf("usage: %v", err)
	}
	if limit != 1_000_000 {
		t.Errorf("limit: got %d", limit)
	}
}

func TestSetRepoQuota_NoError(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "rq", "", false)
	if err := st.SetRepoQuota(ctx, rid, 500_000); err != nil {
		t.Errorf("set repo quota: %v", err)
	}
}

func TestUserQuotaUsage_SumsRepoSizes(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	r1, _ := st.CreateRepo(ctx, uid, "r1", "", false)
	r2, _ := st.CreateRepo(ctx, uid, "r2", "", false)
	st.UpdateRepoSize(ctx, r1, 100)
	st.UpdateRepoSize(ctx, r2, 250)

	used, _, err := st.UserQuotaUsage(ctx, uid)
	if err != nil {
		t.Fatalf("usage: %v", err)
	}
	if used != 350 {
		t.Errorf("used: got %d, want 350", used)
	}
}

func TestUserQuotaUsage_SoftDeletedReposExcluded(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	r1, _ := st.CreateRepo(ctx, uid, "live", "", false)
	r2, _ := st.CreateRepo(ctx, uid, "trashed", "", false)
	st.UpdateRepoSize(ctx, r1, 1000)
	st.UpdateRepoSize(ctx, r2, 9999)
	st.SoftDeleteRepo(ctx, r2)

	used, _, _ := st.UserQuotaUsage(ctx, uid)
	if used != 1000 {
		t.Errorf("used (excluding trashed): got %d, want 1000", used)
	}
}

// ---------------- Storage jobs ----------------

func TestStartFinishStorageJob_LastReturnsLatest(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()

	id1, err := st.StartStorageJob(ctx, "scrub")
	if err != nil {
		t.Fatalf("start: %v", err)
	}
	if id1 == 0 {
		t.Error("zero id from StartStorageJob")
	}
	if err := st.FinishStorageJob(ctx, id1, "ok", 100, 5, "scrubbed"); err != nil {
		t.Fatalf("finish: %v", err)
	}

	last, err := st.LastStorageJob(ctx, "scrub")
	if err != nil {
		t.Fatalf("last: %v", err)
	}
	if last.ID != id1 || last.Status != "ok" || last.ItemsSeen != 100 || last.ItemsActed != 5 {
		t.Errorf("last job: %+v", last)
	}
}

func TestLastStorageJob_UnknownKind(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	// No job of this kind seeded: should return error.
	_, err := st.LastStorageJob(context.Background(), "never-ran")
	if err == nil {
		t.Error("expected error for unknown kind")
	}
}

func TestListAccessibleRepos_FiltersDeleted(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	live, _ := st.CreateRepo(ctx, uid, "live", "", false)
	trashed, _ := st.CreateRepo(ctx, uid, "trashed", "", false)
	st.SoftDeleteRepo(ctx, trashed)

	all, err := st.ListAccessibleRepos(ctx, uid, false)
	if err != nil {
		t.Fatalf("list active: %v", err)
	}
	var sawLive, sawTrashed bool
	for _, r := range all {
		if r.ID == live {
			sawLive = true
		}
		if r.ID == trashed {
			sawTrashed = true
		}
	}
	if !sawLive {
		t.Error("live repo missing")
	}
	if sawTrashed {
		t.Error("trashed repo leaked into active list")
	}
}
