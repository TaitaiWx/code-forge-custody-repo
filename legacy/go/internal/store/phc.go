package store

import (
	"crypto/rand"
	"crypto/subtle"
	"encoding/base64"
	"fmt"
	"strings"
)

func readRandom(b []byte) (int, error) { return rand.Read(b) }

func constantTimeEqual(a, b []byte) bool { return subtle.ConstantTimeCompare(a, b) == 1 }

// encodePHC builds an argon2id PHC string.
func encodePHC(p argonParams, salt, hash []byte) string {
	return fmt.Sprintf("$argon2id$v=19$m=%d,t=%d,p=%d$%s$%s",
		p.memory, p.time, p.threads,
		base64.RawStdEncoding.EncodeToString(salt),
		base64.RawStdEncoding.EncodeToString(hash))
}

// Upper bounds on parameters accepted from a stored hash, so a corrupted or
// hostile password_hash row can't make a login attempt allocate gigabytes.
const (
	maxArgonMemory = 1 << 20 // 1 GiB, in KiB
	maxArgonTime   = 16
	maxArgonKeyLen = 64
	minArgonKeyLen = 16
)

// decodePHC parses an argon2id PHC string. Returns params, salt, hash, ok.
func decodePHC(s string) (argonParams, []byte, []byte, bool) {
	var p argonParams
	parts := strings.Split(s, "$")
	if len(parts) != 6 {
		return p, nil, nil, false
	}
	if parts[1] != "argon2id" {
		return p, nil, nil, false
	}
	if parts[2] != "v=19" {
		return p, nil, nil, false
	}
	var m, t, par uint64
	if _, err := fmt.Sscanf(parts[3], "m=%d,t=%d,p=%d", &m, &t, &par); err != nil {
		return p, nil, nil, false
	}
	if m == 0 || m > maxArgonMemory || t == 0 || t > maxArgonTime || par == 0 || par > 255 {
		return p, nil, nil, false
	}
	p = argonParams{time: uint32(t), memory: uint32(m), threads: uint8(par)}
	salt, err := base64.RawStdEncoding.DecodeString(parts[4])
	if err != nil {
		return p, nil, nil, false
	}
	hash, err := base64.RawStdEncoding.DecodeString(parts[5])
	if err != nil || len(hash) < minArgonKeyLen || len(hash) > maxArgonKeyLen {
		return p, nil, nil, false
	}
	return p, salt, hash, true
}
