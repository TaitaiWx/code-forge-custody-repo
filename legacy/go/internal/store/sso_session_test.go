package store

import (
	"errors"
	"testing"
)

func TestSSOSessionsRequireCurrentProviderVersion(t *testing.T) {
	t.Parallel()
	s := newTestStore(t)
	ctx := t.Context()
	uid, err := s.CreateUser(ctx, "alice", "alice@example.test", "alicepass1234", false)
	if err != nil {
		t.Fatal(err)
	}
	provider := SSOProvider{Kind: "oidc", Name: "corp", Config: map[string]any{"client_id": "old"}}
	if _, err := s.CreateSSOProvider(ctx, provider, nil); err != nil {
		t.Fatal(err)
	}
	original, err := s.GetSSOProviderVersion(ctx, "oidc", "corp")
	if err != nil {
		t.Fatal(err)
	}
	provider.Config["client_id"] = "new"
	if _, err := s.CreateSSOProvider(ctx, provider, nil); err != nil {
		t.Fatal(err)
	}
	if _, err := s.CreateSSOSession(ctx, uid, "127.0.0.1", "test", &original); !errors.Is(err, ErrSSOProviderChanged) {
		t.Fatalf("superseded version issued a session: %v", err)
	}
	current, err := s.GetSSOProviderVersion(ctx, "oidc", "corp")
	if err != nil {
		t.Fatal(err)
	}
	if current.ID != original.ID || current.Revision == original.Revision {
		t.Fatalf("provider replacement did not advance its revision")
	}
	if _, err := s.CreateSSOSession(ctx, uid, "127.0.0.1", "test", &current); err != nil {
		t.Fatalf("current provider failed to issue a session: %v", err)
	}
	if err := s.DeleteSSOProvider(ctx, "oidc", "corp"); err != nil {
		t.Fatal(err)
	}
	if _, err := s.CreateSSOSession(ctx, uid, "127.0.0.1", "test", &current); !errors.Is(err, ErrSSOProviderChanged) {
		t.Fatalf("deleted provider issued a session: %v", err)
	}
	sessions, err := s.ListSessionsForUser(ctx, uid)
	if err != nil || len(sessions) != 1 {
		t.Fatalf("expected one session from the current revision, got %d: %v", len(sessions), err)
	}
}
