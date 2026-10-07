package store

import (
	"context"
	"testing"
)

func TestSecretRoundtrip(t *testing.T) {
	t.Parallel()
	key := DeriveSecretKey("super-secret-internal-token-123")
	enc, err := EncryptSecret(key, "my-api-key-value")
	if err != nil {
		t.Fatalf("encrypt: %v", err)
	}
	if len(enc) < 20 {
		t.Errorf("ciphertext too short: %q", enc)
	}
	pt, err := DecryptSecret(key, enc)
	if err != nil {
		t.Fatalf("decrypt: %v", err)
	}
	if pt != "my-api-key-value" {
		t.Errorf("plaintext mismatch: %q", pt)
	}
}

func TestSecretWrongKey(t *testing.T) {
	t.Parallel()
	enc, _ := EncryptSecret(DeriveSecretKey("token-A"), "secret")
	if _, err := DecryptSecret(DeriveSecretKey("token-B"), enc); err == nil {
		t.Error("expected decrypt to fail with wrong key")
	}
}

func TestSecretsCRUD(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)

	key := DeriveSecretKey("test-token")
	enc, _ := EncryptSecret(key, "deploy-token-value")
	if _, err := st.PutSecret(ctx, rid, "DEPLOY_TOKEN", enc); err != nil {
		t.Fatalf("put: %v", err)
	}
	// Update existing.
	enc2, _ := EncryptSecret(key, "deploy-token-value-v2")
	if _, err := st.PutSecret(ctx, rid, "DEPLOY_TOKEN", enc2); err != nil {
		t.Fatalf("update: %v", err)
	}
	list, _ := st.ListSecrets(ctx, rid)
	if len(list) != 1 {
		t.Errorf("expected 1 secret, got %d", len(list))
	}
	values, err := st.SecretValues(ctx, rid, key)
	if err != nil {
		t.Fatalf("values: %v", err)
	}
	if values["DEPLOY_TOKEN"] != "deploy-token-value-v2" {
		t.Errorf("wrong value: %q", values["DEPLOY_TOKEN"])
	}
	if err := st.DeleteSecret(ctx, rid, "DEPLOY_TOKEN"); err != nil {
		t.Fatal(err)
	}
}

func TestLabelsCRUD(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)

	id, err := st.CreateLabel(ctx, rid, "bug", "#ff0000", "Something is broken")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := st.CreateLabel(ctx, rid, "enhancement", "#00ff00", ""); err != nil {
		t.Fatal(err)
	}
	ls, _ := st.ListLabels(ctx, rid)
	if len(ls) != 2 {
		t.Errorf("want 2 labels, got %d", len(ls))
	}
	// Assign labels to an issue.
	issue, _ := st.CreateIssue(ctx, rid, uid, "first bug", "")
	if err := st.SetIssueLabels(ctx, issue.ID, []int64{id}); err != nil {
		t.Fatalf("set labels: %v", err)
	}
	got, _ := st.IssueLabels(ctx, issue.ID)
	if len(got) != 1 || got[0].Name != "bug" {
		t.Errorf("issue labels: %+v", got)
	}
}

func TestNotificationsAndWatch(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	owner, _ := st.CreateUser(ctx, "owner", "o@x.com", "password1234", false)
	watcher, _ := st.CreateUser(ctx, "watch", "w@x.com", "password1234", false)
	rid, _ := st.CreateRepo(ctx, owner, "r", "", false)

	if err := st.Watch(ctx, watcher, rid); err != nil {
		t.Fatal(err)
	}
	if !st.IsWatching(ctx, watcher, rid) {
		t.Error("should be watching")
	}
	w, _ := st.WatchersOf(ctx, rid, owner)
	if len(w) != 1 || w[0] != watcher {
		t.Errorf("watchers: %+v", w)
	}

	st.Notify(ctx, watcher, &rid, "test", "summary", "/url")
	if c := st.UnreadNotificationCount(ctx, watcher); c != 1 {
		t.Errorf("unread count: %d", c)
	}
	ns, _ := st.ListNotifications(ctx, watcher, true, 10)
	if len(ns) != 1 {
		t.Errorf("want 1 notif: %+v", ns)
	}
	_ = st.MarkNotificationRead(ctx, watcher, ns[0].ID)
	if c := st.UnreadNotificationCount(ctx, watcher); c != 0 {
		t.Errorf("after mark read, want 0: %d", c)
	}
}
