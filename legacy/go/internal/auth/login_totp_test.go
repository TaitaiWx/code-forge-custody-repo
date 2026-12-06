package auth

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

func TestTOTPStaging_RoundTrip(t *testing.T) {
	ctx := context.Background()
	s := New(newTestStore(t))
	uid, err := s.st.CreateUser(ctx, "totp-roundtrip", "totp@example.test", "test-password", false)
	if err != nil {
		t.Fatal(err)
	}
	tok := stageTestTOTP(t, s, uid, time.Now().Add(TwoFactorTTL))
	other := New(s.st)
	got, err := other.consumeTOTP(ctx, tok, "")
	if err != nil {
		t.Fatalf("second auth service rejected fresh token: %v", err)
	}
	if got.UserID != uid || got.IP != "1.2.3.4" || got.UserAgent != "ua" {
		t.Errorf("round-trip mismatch: %+v", got)
	}
	if _, err := s.consumeTOTP(ctx, tok, ""); !errors.Is(err, store.ErrNotFound) {
		t.Errorf("second consume = %v, want not found", err)
	}
}

func TestTOTPStaging_Expiry(t *testing.T) {
	ctx := context.Background()
	s := New(newTestStore(t))
	uid, err := s.st.CreateUser(ctx, "totp-expired", "totp@example.test", "test-password", false)
	if err != nil {
		t.Fatal(err)
	}
	tok := stageTestTOTP(t, s, uid, time.Now().Add(-time.Minute))
	if _, err := s.consumeTOTP(ctx, tok, ""); !errors.Is(err, store.ErrNotFound) {
		t.Errorf("consume expired token = %v, want not found", err)
	}
}

func stageTestTOTP(t *testing.T, svc *Service, userID int64, expires time.Time) string {
	t.Helper()
	ctx := context.Background()
	user, err := svc.st.GetActiveUserByID(ctx, userID)
	if err != nil {
		t.Fatal(err)
	}
	token, err := svc.stageTOTP(ctx, pendingTOTPLogin{
		UserID: userID, IP: "1.2.3.4", UserAgent: "ua",
		PasswordDigest: store.AuthChallengeKey(user.PasswordHash), Expires: expires,
	})
	if err != nil {
		t.Fatal(err)
	}
	return token
}

func TestIsTOTPRetry(t *testing.T) {
	if IsTOTPRetry(nil) != "" {
		t.Error("nil should not be retry")
	}
	e := &totpRetryError{Staging: "abcd"}
	if got := IsTOTPRetry(e); got != "abcd" {
		t.Errorf("retry token: %q", got)
	}
}
