package auth

import (
	"crypto/rand"
	"encoding/hex"
	"sync"
	"time"
)

func newSecretHex(n int) string {
	b := make([]byte, n)
	_, _ = rand.Read(b)
	return hex.EncodeToString(b)
}

// pendingTOTPLogin is an ephemeral, in-memory record created when a user
// passes step 1 (password) but still needs to complete step 2 (TOTP).
// We keep it in memory because it expires in ~5 minutes and the volume is
// trivially small even for a busy server.
type pendingTOTPLogin struct {
	userID    int64
	ip        string
	userAgent string
	expiresAt time.Time
}

type totpStore struct {
	mu sync.Mutex
	m  map[string]pendingTOTPLogin
}

var totpStaging = &totpStore{m: map[string]pendingTOTPLogin{}}

// TwoFactorTTL is how long the user has to complete TOTP after step 1.
const TwoFactorTTL = 5 * time.Minute

// stageTOTP records a pending login and returns the staging token.
func (s *totpStore) stage(userID int64, ip, ua string) string {
	tok := newSecretHex(24)
	s.mu.Lock()
	s.m[tok] = pendingTOTPLogin{
		userID: userID, ip: ip, userAgent: ua,
		expiresAt: time.Now().Add(TwoFactorTTL),
	}
	// Best-effort GC: drop expired entries while we hold the lock.
	for k, v := range s.m {
		if time.Now().After(v.expiresAt) {
			delete(s.m, k)
		}
	}
	s.mu.Unlock()
	return tok
}

func (s *totpStore) consume(tok string) (pendingTOTPLogin, bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	p, ok := s.m[tok]
	if !ok || time.Now().After(p.expiresAt) {
		delete(s.m, tok)
		return pendingTOTPLogin{}, false
	}
	delete(s.m, tok)
	return p, true
}
