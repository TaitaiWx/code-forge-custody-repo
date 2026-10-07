package auth

import (
	"strings"
	"testing"
	"time"
)

func TestGenerateSecretReturnsBase32(t *testing.T) {
	s, err := GenerateSecret()
	if err != nil {
		t.Fatal(err)
	}
	if len(s) < 16 {
		t.Errorf("secret too short: %q", s)
	}
	for _, c := range s {
		if !((c >= 'A' && c <= 'Z') || (c >= '2' && c <= '7')) {
			t.Errorf("non-base32 char in secret: %q", c)
			break
		}
	}
}

func TestCurrentCodeAndVerify(t *testing.T) {
	secret := "JBSWY3DPEHPK3PXP"  // RFC 6238 test secret
	now := time.Unix(59, 0).UTC() // expected code at counter=1
	code, err := CurrentCode(secret, now)
	if err != nil {
		t.Fatalf("current: %v", err)
	}
	if len(code) != 6 {
		t.Errorf("expected 6 digits, got %q", code)
	}
	if !VerifyCode(secret, code, now) {
		t.Errorf("verify should accept fresh code")
	}
	if !VerifyCode(secret, code, now.Add(20*time.Second)) {
		t.Errorf("verify should accept within ±1 step (clock drift)")
	}
	if VerifyCode(secret, code, now.Add(2*time.Minute)) {
		t.Errorf("verify should REJECT >1 step drift")
	}
}

func TestOTPAuthURL(t *testing.T) {
	url := OTPAuthURL("forged", "alice", "JBSWY3DPEHPK3PXP")
	for _, want := range []string{"otpauth://totp/", "issuer=forged", "secret=JBSWY3DPEHPK3PXP", "alice"} {
		if !strings.Contains(url, want) {
			t.Errorf("URL missing %q: %s", want, url)
		}
	}
}

func TestVerifyCodeRejectsWrongCode(t *testing.T) {
	secret := "JBSWY3DPEHPK3PXP"
	if VerifyCode(secret, "000000", time.Now()) {
		t.Error("000000 should not match a real time-based code")
	}
}
