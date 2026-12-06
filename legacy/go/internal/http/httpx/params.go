package httpx

import (
	"strconv"
	"strings"
)

// helpers

func AtoiDefault(s string, def int) int {
	if s == "" {
		return def
	}
	n, err := strconv.Atoi(s)
	if err != nil {
		return def
	}
	return n
}

func Truncate(s string, n int) string {
	if len(s) <= n {
		return s
	}
	return s[:n] + "…"
}

func ValidRepoName(name string) bool {
	// Wiki repositories already use <name>.wiki.git on the shared volume.
	if len(name) == 0 || len(name) > 64 || name == "." || name == ".." || strings.HasSuffix(strings.ToLower(name), ".wiki") {
		return false
	}
	for _, c := range name {
		switch {
		case c >= 'a' && c <= 'z':
		case c >= 'A' && c <= 'Z':
		case c >= '0' && c <= '9':
		case c == '-' || c == '_' || c == '.':
		default:
			return false
		}
	}
	return true
}
