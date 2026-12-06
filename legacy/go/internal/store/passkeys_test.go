package store

import (
	"context"
	"errors"
	"testing"
	"time"
)

func TestAuthChallengeOneShotAcrossConnections(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	now := time.Now()
	token, err := st.SaveAuthChallenge(ctx, "test-passkey", "browser-a", nil, []byte("challenge"), now.Add(time.Minute))
	if err != nil {
		t.Fatal(err)
	}
	if _, err := st.ConsumeAuthChallenge(ctx, "test-passkey", "browser-b", token, now); !errors.Is(err, ErrNotFound) {
		t.Fatalf("wrong browser consumed challenge: %v", err)
	}
	start := make(chan struct{})
	results := make(chan error, 2)
	for range 2 {
		go func() {
			<-start
			_, err := st.ConsumeAuthChallenge(ctx, "test-passkey", "browser-a", token, now)
			results <- err
		}()
	}
	close(start)
	successes := 0
	for range 2 {
		err := <-results
		if err == nil {
			successes++
		} else if !errors.Is(err, ErrNotFound) {
			t.Fatal(err)
		}
	}
	if successes != 1 {
		t.Fatalf("challenge redeemed %d times, want one", successes)
	}
}

func TestPasskeySessionAndEnrollmentRespectCurrentAccountState(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	id, err := st.CreateUser(ctx, "passkey-user", "passkey@example.test", "test-password", false)
	if err != nil {
		t.Fatal(err)
	}
	user, err := st.GetActiveUserByID(ctx, id)
	if err != nil {
		t.Fatal(err)
	}
	management, err := st.CreateSession(ctx, id, "192.0.2.2", "browser")
	if err != nil {
		t.Fatal(err)
	}
	key := Passkey{UserID: id, Name: "Test key", RPID: "localhost", CredentialID: "fixture-id", Credential: "{}"}
	passwordOnly := CredentialVerificationDigest(user.PasswordHash, "", false)
	const secret = "SECRET-FIXTURE"
	if err := st.SetTOTPSecret(ctx, id, secret, true); err != nil {
		t.Fatal(err)
	}
	if _, err := st.CreatePasskey(ctx, key, management.Token, passwordOnly); !errors.Is(err, ErrCredentialVerificationChanged) {
		t.Fatalf("enrollment begun before TOTP activation succeeded: %v", err)
	}
	key, err = st.CreatePasskey(ctx, key, management.Token, CredentialVerificationDigest(user.PasswordHash, secret, true))
	if err != nil {
		t.Fatal(err)
	}
	if _, err := st.CreatePasskeySession(ctx, id, key.ID, "", "browser", ""); !errors.Is(err, ErrNotFound) {
		t.Fatalf("passkey skipped enabled TOTP: %v", err)
	}
	login, err := st.CreatePasskeySession(ctx, id, key.ID, "", "browser", secret)
	if err != nil {
		t.Fatalf("passkey session with second factor: %v", err)
	}
	org, err := st.CreateOrg(ctx, "passkey-policy", "", id)
	if err != nil {
		t.Fatal(err)
	}
	policy, err := st.GetOrgPolicy(ctx, org.ID)
	if err != nil {
		t.Fatal(err)
	}
	policy.RequireSSO = true
	if err := st.UpdateOrgPolicy(ctx, *policy); err != nil {
		t.Fatal(err)
	}
	if _, err := st.CreatePasskeySession(ctx, id, key.ID, "", "browser", secret); !errors.Is(err, ErrNotFound) {
		t.Fatalf("passkey skipped required SSO: %v", err)
	}
	policy.RequireSSO = false
	if err := st.UpdateOrgPolicy(ctx, *policy); err != nil {
		t.Fatal(err)
	}
	if n, err := st.RevokeUserPasskeys(ctx, id); n != 1 || err != nil {
		t.Fatalf("admin revocation count=%d err=%v", n, err)
	}
	if _, err := st.GetSession(ctx, login.Token); !errors.Is(err, ErrNotFound) {
		t.Fatalf("login session survived admin revocation: %v", err)
	}
	if _, err := st.CreatePasskeySession(ctx, id, key.ID, "", "browser", secret); !errors.Is(err, ErrNotFound) {
		t.Fatalf("revoked credential issued a session: %v", err)
	}
}
