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
func encodePHC(salt, hash []byte) string {
	return fmt.Sprintf("$argon2id$v=19$m=%d,t=%d,p=%d$%s$%s",
		argonMemory, argonTime, argonThreads,
		base64.RawStdEncoding.EncodeToString(salt),
		base64.RawStdEncoding.EncodeToString(hash))
}

// decodePHC parses an argon2id PHC string. Returns salt, hash, ok.
func decodePHC(s string) ([]byte, []byte, bool) {
	parts := strings.Split(s, "$")
	if len(parts) != 6 {
		return nil, nil, false
	}
	if parts[1] != "argon2id" {
		return nil, nil, false
	}
	if parts[2] != "v=19" {
		return nil, nil, false
	}
	salt, err := base64.RawStdEncoding.DecodeString(parts[4])
	if err != nil {
		return nil, nil, false
	}
	hash, err := base64.RawStdEncoding.DecodeString(parts[5])
	if err != nil {
		return nil, nil, false
	}
	return salt, hash, true
}
