package auth

import (
	"testing"
	"time"
)

func TestTOTPStaging_RoundTrip(t *testing.T) {
	tok := totpStaging.stage(42, "1.2.3.4", "ua")
	if tok == "" {
		t.Fatal("stage returned empty token")
	}
	got, ok := totpStaging.consume(tok)
	if !ok {
		t.Fatal("consume rejected fresh token")
	}
	if got.userID != 42 || got.ip != "1.2.3.4" || got.userAgent != "ua" {
		t.Errorf("round-trip mismatch: %+v", got)
	}
	// Second consume must fail (single-use).
	if _, ok := totpStaging.consume(tok); ok {
		t.Error("token consumed twice")
	}
}

func TestTOTPStaging_Expiry(t *testing.T) {
	tok := totpStaging.stage(7, "", "")
	// Force-expire by reaching into the map directly.
	totpStaging.mu.Lock()
	if p, ok := totpStaging.m[tok]; ok {
		p.expiresAt = time.Now().Add(-1 * time.Minute)
		totpStaging.m[tok] = p
	}
	totpStaging.mu.Unlock()
	if _, ok := totpStaging.consume(tok); ok {
		t.Error("expired token accepted")
	}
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
