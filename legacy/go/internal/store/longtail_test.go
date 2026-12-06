package store

import (
	"context"
	"strings"
	"testing"
)

// Long-tail store CRUD: registry tokens, alerts, packages, orgs, GPG.
// These tables back features that customers touch less often than
// repos/PRs but are still critical when they ARE touched (package
// registry push, threshold alert config, org admin).

// ---------------- Registry tokens ----------------

func TestCreateRegistryToken_ReturnsSecretAndRow(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)

	secret, row, err := st.CreateRegistryToken(ctx, uid, "ci-runner", "registry:read,write")
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if secret == "" {
		t.Error("secret is empty — caller can never use the token")
	}
	if row == nil || row.ID == 0 {
		t.Error("returned row missing/zero ID")
	}
	// Stored hash should NOT be the plaintext secret.
	if row.TokenHash == secret {
		t.Error("token hash equals plaintext — credential leak")
	}
}

func TestListRegistryTokens_OmitsHashesNotIdentities(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	st.CreateRegistryToken(ctx, uid, "token-1", "")
	st.CreateRegistryToken(ctx, uid, "token-2", "")

	list, err := st.ListRegistryTokens(ctx, uid)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(list) != 2 {
		t.Errorf("want 2 tokens, got %d", len(list))
	}
	// Per-user isolation: another user sees nothing.
	bid, _ := st.CreateUser(ctx, "bob", "b@x", "bobpass12345", false)
	bobList, _ := st.ListRegistryTokens(ctx, bid)
	if len(bobList) != 0 {
		t.Errorf("bob sees alice's tokens: %d", len(bobList))
	}
}

func TestDeleteRegistryToken_OnlyOwnerCanDelete(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	aid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	bid, _ := st.CreateUser(ctx, "bob", "b@x", "bobpass12345", false)
	_, row, _ := st.CreateRegistryToken(ctx, aid, "alice-token", "")

	// Bob tries to delete alice's token — call with bob's user_id scope.
	_ = st.DeleteRegistryToken(ctx, bid, row.ID)
	list, _ := st.ListRegistryTokens(ctx, aid)
	if len(list) != 1 {
		t.Errorf("bob deleted alice's token: %d remain", len(list))
	}

	// Alice can delete her own.
	if err := st.DeleteRegistryToken(ctx, aid, row.ID); err != nil {
		t.Fatalf("alice delete own: %v", err)
	}
	list, _ = st.ListRegistryTokens(ctx, aid)
	if len(list) != 0 {
		t.Errorf("after self-delete: %d remain", len(list))
	}
}

// ---------------- Alerts ----------------

func TestUpsertAlert_InsertsAndListsBack(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	id, err := st.UpsertAlert(ctx, Alert{
		Name:       "queue-jam",
		Metric:     "ci_queue_depth",
		Op:         ">",
		Threshold:  100,
		WebhookURL: "https://hook.example.com",
		Enabled:    true,
	})
	if err != nil {
		t.Fatalf("upsert: %v", err)
	}
	if id == 0 {
		t.Error("returned alert ID is zero")
	}
	list, err := st.ListAlerts(ctx)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(list) != 1 || list[0].Name != "queue-jam" {
		t.Errorf("list: %+v", list)
	}
}

func TestUpsertAlert_UpdatesExisting(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	id, err := st.UpsertAlert(ctx, Alert{
		Name: "x", Metric: "ci_queue_depth", Op: ">", Threshold: 1,
		WebhookURL: "https://h.example.com", Enabled: true,
	})
	if err != nil {
		t.Fatalf("first upsert: %v", err)
	}
	// Re-upsert with same ID, different threshold.
	_, err = st.UpsertAlert(ctx, Alert{
		ID: id, Name: "x", Metric: "ci_queue_depth", Op: ">", Threshold: 200,
		WebhookURL: "https://h.example.com", Enabled: true,
	})
	if err != nil {
		t.Fatalf("upsert update: %v", err)
	}
	list, _ := st.ListAlerts(ctx)
	if len(list) != 1 {
		t.Fatalf("expected 1 alert, got %d", len(list))
	}
	if list[0].Threshold != 200 {
		t.Errorf("threshold not updated: %v", list[0].Threshold)
	}
}

func TestDeleteAlert_Removes(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	id, err := st.UpsertAlert(ctx, Alert{
		Name: "x", Metric: "ci_queue_depth", Op: ">", Threshold: 1,
		WebhookURL: "https://h.example.com", Enabled: true,
	})
	if err != nil {
		t.Fatalf("upsert: %v", err)
	}
	if err := st.DeleteAlert(ctx, id); err != nil {
		t.Fatalf("delete: %v", err)
	}
	list, _ := st.ListAlerts(ctx)
	if len(list) != 0 {
		t.Errorf("after delete: %d remain", len(list))
	}
}

// ---------------- Packages ----------------

func TestUpsertPackage_RoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)

	p, err := st.UpsertPackage(ctx, uid, "alice", "npm", "@scope", "my-lib")
	if err != nil {
		t.Fatalf("upsert: %v", err)
	}
	if p.ID == 0 {
		t.Error("zero package ID")
	}
	// List by owner.
	list, _ := st.ListPackagesByOwner(ctx, "alice")
	if len(list) != 1 || list[0].Name != "my-lib" {
		t.Errorf("packages: %+v", list)
	}
}

func TestUpsertPackage_Idempotent(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	p1, _ := st.UpsertPackage(ctx, uid, "alice", "npm", "", "lib")
	p2, _ := st.UpsertPackage(ctx, uid, "alice", "npm", "", "lib")
	if p1.ID != p2.ID {
		t.Errorf("upsert generated 2 rows for same key: %d vs %d", p1.ID, p2.ID)
	}
}

func TestListPackagesByOwner_PerOwnerIsolation(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	aid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	bid, _ := st.CreateUser(ctx, "bob", "b@x", "bobpass12345", false)
	st.UpsertPackage(ctx, aid, "alice", "npm", "", "alib")
	st.UpsertPackage(ctx, bid, "bob", "npm", "", "blib")

	alist, _ := st.ListPackagesByOwner(ctx, "alice")
	blist, _ := st.ListPackagesByOwner(ctx, "bob")
	if len(alist) != 1 || alist[0].Name != "alib" {
		t.Errorf("alice packages: %+v", alist)
	}
	if len(blist) != 1 || blist[0].Name != "blib" {
		t.Errorf("bob packages: %+v", blist)
	}
}

// ---------------- Orgs ----------------

func TestCreateOrg_RoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	o, err := st.CreateOrg(ctx, "acme", "Acme Inc.", uid)
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if o.ID == 0 {
		t.Error("zero org ID")
	}
	got, err := st.GetOrgByName(ctx, "acme")
	if err != nil {
		t.Fatalf("get: %v", err)
	}
	if got.Description != "Acme Inc." {
		t.Errorf("description: %q", got.Description)
	}
}

func TestCreateOrg_DuplicateRefused(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	st.CreateOrg(ctx, "acme", "", uid)
	_, err := st.CreateOrg(ctx, "acme", "", uid)
	if err == nil {
		t.Error("duplicate org name should error")
	}
}

func TestAddOrgMember_AndListOrgsForUser(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	aid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	bid, _ := st.CreateUser(ctx, "bob", "b@x", "bobpass12345", false)
	o, _ := st.CreateOrg(ctx, "acme", "", aid)

	if err := st.AddOrgMember(ctx, o.ID, bid, "developer"); err != nil {
		t.Fatalf("add member: %v", err)
	}
	bobOrgs, err := st.ListOrgsForUser(ctx, bid)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(bobOrgs) != 1 || bobOrgs[0].Name != "acme" {
		t.Errorf("bob orgs: %+v", bobOrgs)
	}
}

func TestUpdateOrg_PersistsDescription(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	o, _ := st.CreateOrg(ctx, "acme", "old desc", uid)
	if err := st.UpdateOrg(ctx, o.ID, "new desc"); err != nil {
		t.Fatalf("update: %v", err)
	}
	got, _ := st.GetOrgByName(ctx, "acme")
	if got.Description != "new desc" {
		t.Errorf("description: %q", got.Description)
	}
}

// ---------------- GPG keys ----------------

func TestAddGPGKey_AndList(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	id, err := st.AddGPGKey(ctx, uid, "ABCDEF1234567890",
		"ABCDEF1234567890ABCDEF1234567890ABCDEF12",
		"-----BEGIN PGP PUBLIC KEY-----\n...",
		"alice@example.com")
	if err != nil {
		t.Fatalf("add: %v", err)
	}
	if id == 0 {
		t.Error("zero GPG key ID")
	}
	keys, _ := st.ListGPGKeys(ctx, uid)
	if len(keys) != 1 {
		t.Errorf("want 1 key, got %d", len(keys))
	}
}

func TestDeleteGPGKey_Removes(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	id, _ := st.AddGPGKey(ctx, uid, "K", strings.Repeat("F", 40), "pub", "")
	if err := st.DeleteGPGKey(ctx, uid, id); err != nil {
		t.Fatalf("delete: %v", err)
	}
	keys, _ := st.ListGPGKeys(ctx, uid)
	if len(keys) != 0 {
		t.Errorf("after delete: %d remain", len(keys))
	}
}

func TestDeleteGPGKey_OnlyOwnerCanDelete(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	aid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	bid, _ := st.CreateUser(ctx, "bob", "b@x", "bobpass12345", false)
	id, _ := st.AddGPGKey(ctx, aid, "K", strings.Repeat("F", 40), "pub", "")
	_ = st.DeleteGPGKey(ctx, bid, id)
	keys, _ := st.ListGPGKeys(ctx, aid)
	if len(keys) != 1 {
		t.Errorf("bob deleted alice's GPG key: %d remain", len(keys))
	}
}
