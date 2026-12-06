package store

import (
	"context"
	"errors"
	"testing"
)

func TestSSOIdentityOwnershipAcrossAliasesAndProviderChanges(t *testing.T) {
	ctx := context.Background()
	st := newTestStore(t)
	account := func(name string) (*User, *Session, string) {
		t.Helper()
		id, err := st.CreateUser(ctx, name, name+"@example.test", "test-password", false)
		if err != nil {
			t.Fatal(err)
		}
		user, err := st.GetActiveUserByID(ctx, id)
		if err != nil {
			t.Fatal(err)
		}
		session, err := st.CreateSession(ctx, id, "192.0.2.2", "test")
		if err != nil {
			t.Fatal(err)
		}
		return user, session, CredentialVerificationDigest(user.PasswordHash, "", false)
	}
	alice, aliceSession, aliceProof := account("alice")
	bob, bobSession, bobProof := account("bob")
	claim := SSOIdentityClaim{Provider: "oidc:primary", Issuer: "https://issuer.example.test", Subject: "subject"}
	primary, err := st.BindSSOIdentity(ctx, alice.ID, aliceSession.Token, aliceProof, claim, nil)
	if err != nil {
		t.Fatal(err)
	}
	alias := claim
	alias.Provider = "oidc:alternate"
	if _, err := st.BindSSOIdentity(ctx, bob.ID, bobSession.Token, bobProof, alias, nil); !errors.Is(err, ErrExternalIdentityInUse) {
		t.Fatalf("second account claimed the same issuer and subject under an alias: %v", err)
	}
	managed := SSOProvider{Kind: "oidc", Name: "alternate", Config: map[string]any{"issuer": claim.Issuer}}
	if _, err := st.CreateSSOProvider(ctx, managed, nil); err != nil {
		t.Fatal(err)
	}
	version, err := st.GetSSOProviderVersion(ctx, "oidc", "alternate")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := st.BindSSOIdentity(ctx, alice.ID, aliceSession.Token, aliceProof, alias, &version); err != nil {
		t.Fatalf("same account cannot link a second configured alias: %v", err)
	}
	external, err := st.CreateSSOIdentitySession(ctx, primary, "192.0.2.2", "test", nil)
	if err != nil {
		t.Fatal(err)
	}
	methods := []SSOLoginMethod{{Provider: alias.Provider, Issuer: "https://replacement.example.test", Version: &version}}
	if err := st.UnlinkSSOIdentity(ctx, alice.ID, primary.ID, aliceSession.Token, aliceProof, false, methods); !errors.Is(err, ErrLastExternalLogin) {
		t.Fatalf("issuer mismatch counted as alternate login: %v", err)
	}
	managed.Config["issuer"] = "https://replacement.example.test"
	if _, err := st.CreateSSOProvider(ctx, managed, nil); err != nil {
		t.Fatal(err)
	}
	methods[0].Issuer = claim.Issuer
	if err := st.UnlinkSSOIdentity(ctx, alice.ID, primary.ID, aliceSession.Token, aliceProof, false, methods); !errors.Is(err, ErrLastExternalLogin) {
		t.Fatalf("stale provider revision counted as alternate login: %v", err)
	}
	if err := st.UnlinkSSOIdentity(ctx, alice.ID, primary.ID, aliceSession.Token, aliceProof, true, methods); err != nil {
		t.Fatalf("verified local fallback did not permit unlinking: %v", err)
	}
	if _, err := st.GetSession(ctx, external.Token); !errors.Is(err, ErrNotFound) {
		t.Fatalf("unlink retained a browser session: %v", err)
	}
	if _, err := st.CreateSSOIdentitySession(ctx, primary, "", "test", nil); !errors.Is(err, ErrExternalIdentityUnavailable) {
		t.Fatalf("revoked identity issued a session: %v", err)
	}
	newClaim := claim
	newClaim.Provider = "oidc:another"
	newClaim.Email = "new@example.test"
	if _, err := st.ResolveSSOIdentity(ctx, newClaim, nil); !errors.Is(err, ErrExternalIdentityUnavailable) {
		t.Fatalf("revoked principal provisioned an account through a different alias: %v", err)
	}
}

func TestSSOFirstSignInCreatesOneAccountAcrossConcurrentRequests(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	claim := SSOIdentityClaim{Provider: "saml:primary", Issuer: "https://issuer.example.test", Subject: "stable",
		Email: "new@example.test", PreferredUsername: "new-user"}
	type result struct {
		identity SSOIdentity
		err      error
	}
	start := make(chan struct{})
	results := make(chan result, 2)
	for range 2 {
		go func() {
			<-start
			identity, err := st.ResolveSSOIdentity(ctx, claim, nil)
			results <- result{identity, err}
		}()
	}
	close(start)
	first, second := <-results, <-results
	if first.err != nil || second.err != nil || first.identity.UserID == 0 || first.identity.UserID != second.identity.UserID {
		t.Fatalf("first sign-ins did not resolve to one account: %v / %v", first.err, second.err)
	}
	if count, err := st.CountUsers(ctx); count != 1 || err != nil {
		t.Fatalf("first sign-in account count = %d (%v)", count, err)
	}
}
