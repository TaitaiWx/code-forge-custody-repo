package store

import (
	"encoding/json"
	"reflect"
	"strings"
	"testing"
	"time"
)

// Regression test for the Phase-7 customer-blocking bug: structs that
// reach the wire via `writeJSON` MUST have `json:"snake_case"` tags. The
// IssueBoard / Org structs shipped without them, so the API returned
// {"ID":1, "Path":"acme"} instead of {"id":1, "path":"acme"}, and every
// client that called `.id` got undefined back.
//
// This test marshals each wire-visible struct and asserts:
//   (a) every key in the output is snake_case (lowercase + underscores)
//   (b) no key is PascalCase (the Go default when json: tag is missing)
//
// Add new wire-visible structs to the list below as features land. A
// failure here = "you forgot json tags" — the test prints the offending
// key so the fix is obvious.

func TestWireStructs_AreSnakeCase(t *testing.T) {
	t.Parallel()
	// Build one populated instance of each struct that gets returned from
	// an HTTP handler. Zero-value fields would marshal away under
	// omitempty, hiding the test target — populate everything.
	now := time.Date(2026, 5, 13, 0, 0, 0, 0, time.UTC)
	parentID := int64(7)

	subjects := []struct {
		name string
		val  any
	}{
		{"Org", Org{ID: 1, Name: "acme", Description: "x", CreatorID: 2,
			CreatedAt: now, UpdatedAt: now, ParentID: &parentID, Path: "acme"}},
		{"IssueBoard", IssueBoard{ID: 1, RepoID: 2, Name: "b", Description: "d",
			CreatedAt: now, UpdatedAt: now}},
		{"IssueBoardColumn", IssueBoardColumn{ID: 1, BoardID: 2, Title: "t",
			State: "open", Position: 0, CreatedAt: now}},
		{"IssueBoardCard", IssueBoardCard{ID: 1, BoardID: 2, ColumnID: 3,
			IssueID: 4, Position: 1.5, UpdatedAt: now}},
	}

	for _, s := range subjects {
		t.Run(s.name, func(t *testing.T) {
			raw, err := json.Marshal(s.val)
			if err != nil {
				t.Fatalf("marshal: %v", err)
			}
			var asMap map[string]any
			if err := json.Unmarshal(raw, &asMap); err != nil {
				t.Fatalf("unmarshal: %v\nraw: %s", err, raw)
			}
			for key := range asMap {
				if hasUpper(key) {
					t.Errorf("%s wire key %q is not snake_case — add a json:\"%s\" tag",
						s.name, key, toSnake(key))
				}
				if strings.Contains(key, " ") {
					t.Errorf("%s wire key %q has whitespace", s.name, key)
				}
			}
		})
	}
}

// TestWireStructs_HaveExpectedKeys pins specific keys that downstream
// clients depend on. If renaming `path` → `full_path` ever feels appealing,
// this test holds the line: changes to wire keys are intentional renames,
// not silent breaking changes.
func TestWireStructs_HaveExpectedKeys(t *testing.T) {
	t.Parallel()
	cases := []struct {
		name  string
		val   any
		wants []string
	}{
		{"Org", Org{Path: "x"}, []string{"id", "name", "path", "parent_id", "creator_id"}},
		{"IssueBoard", IssueBoard{}, []string{"id", "repo_id", "name"}},
		{"IssueBoardColumn", IssueBoardColumn{}, []string{"id", "board_id", "title", "label_id", "state", "position"}},
		{"IssueBoardCard", IssueBoardCard{}, []string{"id", "board_id", "column_id", "issue_id", "position"}},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			raw, _ := json.Marshal(c.val)
			var m map[string]any
			_ = json.Unmarshal(raw, &m)
			keys := make([]string, 0, len(m))
			for k := range m {
				keys = append(keys, k)
			}
			for _, want := range c.wants {
				found := false
				for _, k := range keys {
					if k == want {
						found = true
						break
					}
				}
				if !found {
					t.Errorf("%s missing expected wire key %q\nactual keys: %v",
						c.name, want, keys)
				}
			}
		})
	}
}

func hasUpper(s string) bool {
	for _, r := range s {
		if r >= 'A' && r <= 'Z' {
			return true
		}
	}
	return false
}

// toSnake is best-effort PascalCase → snake_case. Used only for the error
// message, so the dev sees the tag they should have written.
func toSnake(s string) string {
	var b strings.Builder
	for i, r := range s {
		if i > 0 && r >= 'A' && r <= 'Z' {
			b.WriteByte('_')
		}
		if r >= 'A' && r <= 'Z' {
			b.WriteRune(r + 32)
		} else {
			b.WriteRune(r)
		}
	}
	return b.String()
}

// silence unused-package nag if reflect is removed in a future refactor.
var _ = reflect.TypeOf
