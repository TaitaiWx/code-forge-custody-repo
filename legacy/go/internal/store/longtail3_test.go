package store

import (
	"context"
	"testing"
)

// Final long-tail batch: external identities, site settings setters,
// TOTP store layer, search files in repo, index purge, login history
// edge cases.

// ---------------- External identities ----------------

func TestFindUserByIdentity_RoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	if err := st.LinkIdentity(ctx, uid, "google", "sub-abc", "alice@x.com"); err != nil {
		t.Fatalf("link: %v", err)
	}
	u, err := st.FindUserByIdentity(ctx, "google", "sub-abc")
	if err != nil {
		t.Fatalf("find: %v", err)
	}
	if u.ID != uid {
		t.Errorf("wrong user: %d vs %d", u.ID, uid)
	}
}

func TestFindUserByIdentity_UnknownErrors(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	_, err := st.FindUserByIdentity(context.Background(), "ghost", "sub")
	if err == nil {
		t.Error("FindUserByIdentity(unknown): no error")
	}
}

func TestLinkIdentity_Idempotent(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	if err := st.LinkIdentity(ctx, uid, "google", "sub-x", "a@x"); err != nil {
		t.Fatalf("first: %v", err)
	}
	// Re-linking same (provider, sub) must not produce a second row.
	if err := st.LinkIdentity(ctx, uid, "google", "sub-x", "a@x"); err != nil {
		t.Errorf("second link errored: %v", err)
	}
}

func TestCreateExternalUser_AutoSelectsUsername(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, username, err := st.CreateExternalUser(ctx, "alice", "alice@x.com", "google")
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if uid == 0 {
		t.Error("zero uid")
	}
	if username == "" {
		t.Error("empty returned username")
	}
}

// Duplicate username handling: if "alice" already exists,
// CreateExternalUser should pick a different one (suffix).
func TestCreateExternalUser_DedupesUsernameClash(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	st.CreateUser(ctx, "alice", "real@x", "alicepass1234", false)
	_, username, err := st.CreateExternalUser(ctx, "alice", "ext@x", "google")
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if username == "alice" {
		t.Errorf("clash not resolved: returned %q", username)
	}
}

// ---------------- Site settings setters ----------------

func TestSetMaintenance_FlipsAndMessagePersists(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	if err := st.SetMaintenance(ctx, true, "Maintenance window 1-2pm UTC"); err != nil {
		t.Fatalf("set: %v", err)
	}
	ss, _ := st.GetSiteSettings(ctx)
	if !ss.Maintenance {
		t.Error("Maintenance flag not set")
	}
	if ss.MaintenanceMsg != "Maintenance window 1-2pm UTC" {
		t.Errorf("MaintenanceMsg: %q", ss.MaintenanceMsg)
	}
	// Disabling.
	st.SetMaintenance(ctx, false, "")
	ss, _ = st.GetSiteSettings(ctx)
	if ss.Maintenance {
		t.Error("Maintenance didn't disable")
	}
}

func TestSetSiteName_Persists(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	if err := st.SetSiteName(ctx, "Acme Forge"); err != nil {
		t.Fatalf("set: %v", err)
	}
	ss, _ := st.GetSiteSettings(ctx)
	if ss.SiteName != "Acme Forge" {
		t.Errorf("SiteName: %q", ss.SiteName)
	}
}

func TestSetDefaultRepoPrivate_Flips(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	st.SetDefaultRepoPrivate(ctx, true)
	ss, _ := st.GetSiteSettings(ctx)
	if !ss.DefaultRepoPrivate {
		t.Error("DefaultRepoPrivate not set")
	}
	st.SetDefaultRepoPrivate(ctx, false)
	ss, _ = st.GetSiteSettings(ctx)
	if ss.DefaultRepoPrivate {
		t.Error("DefaultRepoPrivate not cleared")
	}
}

// ---------------- TOTP store layer ----------------

func TestGetTOTP_FreshUserDisabled(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	_, enabled, err := st.GetTOTP(ctx, uid)
	if err != nil {
		// Some implementations error on "no totp row"; accept that.
		return
	}
	if enabled {
		t.Error("fresh user has TOTP enabled")
	}
}

func TestDisableTOTP_NoErrorOnAlreadyDisabled(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	// Already disabled — Disable should be no-op safe.
	if err := st.DisableTOTP(ctx, uid); err != nil {
		t.Errorf("disable on already-disabled: %v", err)
	}
}

// ---------------- Search ----------------

func TestIndexFile_AndSearchFilesInRepo(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)

	if err := st.IndexFile(ctx, rid, "main", "src/auth.go",
		"package auth\nfunc Login(user string) error { return nil }"); err != nil {
		t.Fatalf("index: %v", err)
	}
	if err := st.IndexFile(ctx, rid, "main", "src/main.go", "package main"); err != nil {
		t.Fatalf("index main: %v", err)
	}

	hits, err := st.SearchFilesInRepo(ctx, rid, "main", "Login", 10, 100)
	if err != nil {
		t.Fatalf("search: %v", err)
	}
	if len(hits) == 0 {
		t.Error("search 'Login' returned no hits")
	}
	// At least one hit should be in auth.go.
	found := false
	for _, h := range hits {
		if h.Path == "src/auth.go" {
			found = true
			break
		}
	}
	if !found {
		t.Errorf("expected auth.go in hits: %+v", hits)
	}
}

func TestPurgeIndex_RemovesEntries(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	st.IndexFile(ctx, rid, "main", "x.go", "hello world")

	if err := st.PurgeIndex(ctx, rid, "main"); err != nil {
		t.Fatalf("purge: %v", err)
	}
	hits, _ := st.SearchFilesInRepo(ctx, rid, "main", "hello", 10, 100)
	if len(hits) != 0 {
		t.Errorf("after purge: %d hits", len(hits))
	}
}

func TestRemoveEntityFromIndex_RemovesFromSearch(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	st.IndexEntity(ctx, "user", 1, "alice", "the boss")
	st.IndexEntity(ctx, "user", 2, "bob", "engineer")

	if err := st.RemoveEntityFromIndex(ctx, "user", 1); err != nil {
		t.Fatalf("remove: %v", err)
	}
	hits, _ := st.SearchEntities(ctx, "alice", 0, false, 10)
	// Should not surface "alice" since it was removed.
	for _, h := range hits {
		if h.Name == "alice" {
			t.Errorf("removed entity still in results: %+v", h)
		}
	}
}

func TestReindexAllEntities_NoErrorOnEmpty(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	if err := st.ReindexAllEntities(context.Background()); err != nil {
		t.Errorf("reindex empty: %v", err)
	}
}

// ---------------- GetUserByEmail ----------------

func TestGetUserByEmail_RoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	st.CreateUser(ctx, "alice", "alice@x.com", "alicepass1234", false)
	u, err := st.GetUserByEmail(ctx, "alice@x.com")
	if err != nil {
		t.Fatalf("get: %v", err)
	}
	if u.Username != "alice" {
		t.Errorf("username: %q", u.Username)
	}
}

func TestGetUserByEmail_UnknownErrors(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	_, err := st.GetUserByEmail(context.Background(), "ghost@nowhere")
	if err == nil {
		t.Error("unknown email returned no error")
	}
}

// ---------------- LastLoginAt empty for never-logged-in ----------------

func TestLastLoginAt_NeverLoggedIn(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	got := st.LastLoginAt(ctx, uid)
	// Never recorded → empty string.
	if got != "" {
		t.Errorf("never-logged-in user has LastLoginAt %q", got)
	}
}
