package http

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"
)

// List endpoints on an empty instance must return JSON arrays, never null:
// the web UI calls .map/.length on them (a null alerts list crashed the
// admin page). A nil Go slice marshals to null, so this pins both the
// store list functions and writeJSON's nil-slice normalization.
func TestListEndpoints_EmptyInstanceReturnArraysNotNull(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("admin", "adminpass1234", true)
	sess := th.loginAs("admin", "adminpass1234")
	if st, body := th.req("POST", "/api/repos", sess, map[string]any{"name": "empty", "is_private": false}); st != http.StatusCreated {
		t.Fatalf("create repo: %d %s", st, body)
	}

	// Each path returns either a bare array or an object whose listed keys
	// are arrays.
	cases := []struct {
		path string
		keys []string // empty = top-level array expected
	}{
		{"/api/repos", nil},
		{"/api/admin/alerts", nil},
		{"/api/admin/users", nil},
		{"/api/admin/repos", nil},
		{"/api/admin/sso/providers", nil},
		{"/api/admin/audit-sinks", nil},
		{"/api/admin/trash", nil},
		{"/api/admin/system/backups", nil},
		{"/api/runners", nil},
		{"/api/account/gpg-keys", nil},
		{"/api/account/saved-replies", nil},
		{"/api/registry/tokens", nil},
		{"/api/packages", nil},
		{"/api/imports", nil},
		{"/api/my/orgs", nil},
		{"/api/notifications", nil},
		{"/api/user/keys", nil},
		{"/api/user/tokens", nil},
		{"/api/repos/admin/empty/branches", nil},
		{"/api/repos/admin/empty/tags", nil},
		{"/api/repos/admin/empty/releases", nil},
		{"/api/repos/admin/empty/prs", nil},
		{"/api/repos/admin/empty/issues", nil},
		{"/api/repos/admin/empty/labels", nil},
		{"/api/repos/admin/empty/milestones", nil},
		{"/api/repos/admin/empty/collaborators", nil},
		{"/api/repos/admin/empty/webhooks", nil},
		{"/api/repos/admin/empty/pipelines", nil},
		{"/api/repos/admin/empty/protections", nil},
		{"/api/repos/admin/empty/environments", nil},
		{"/api/repos/admin/empty/deployments", nil},
		{"/api/repos/admin/empty/secrets", nil},
		{"/api/repos/admin/empty/boards", nil},
		{"/api/repos/admin/empty/contributors", nil},
		{"/api/repos/admin/empty/topics", nil},
		{"/api/repos/admin/empty/activity", nil},
	}
	for _, c := range cases {
		st, body := th.req("GET", c.path, sess, nil)
		if st != http.StatusOK {
			t.Errorf("GET %s: status %d (%s)", c.path, st, bytes.TrimSpace(body))
			continue
		}
		var v any
		if err := json.Unmarshal(body, &v); err != nil {
			t.Errorf("GET %s: invalid JSON: %v", c.path, err)
			continue
		}
		if v == nil {
			t.Errorf("GET %s: body is null, want []", c.path)
			continue
		}
		obj, isObj := v.(map[string]any)
		if !isObj {
			if _, isArr := v.([]any); !isArr {
				t.Errorf("GET %s: want array or object, got %s", c.path, bytes.TrimSpace(body))
			}
			continue
		}
		// Object envelope: no array-ish key may be null.
		for k, val := range obj {
			if val == nil && (k == "items" || k == "data" || k == "results" || k == "entries") {
				t.Errorf("GET %s: %q is null, want []", c.path, k)
			}
		}
	}
}

func TestWriteJSON_NilSlicesEncodeAsEmptyArrays(t *testing.T) {
	t.Parallel()
	type resp struct {
		Items []string `json:"items"`
		Opt   []string `json:"opt,omitempty"`
		Name  string   `json:"name"`
	}
	var nilSlice []int
	cases := []struct {
		name string
		body any
		want string
	}{
		{"bare nil slice", nilSlice, `[]`},
		{"map envelope", map[string]any{"items": nilSlice, "total": 0}, `{"items":[],"total":0}`},
		{"struct", resp{Name: "x"}, `{"items":[],"name":"x"}`},
		{"struct pointer", &resp{Name: "x"}, `{"items":[],"name":"x"}`},
		{"non-nil untouched", []int{1}, `[1]`},
		{"nil body", nil, `null`},
	}
	for _, c := range cases {
		rr := httptest.NewRecorder()
		writeJSON(rr, http.StatusOK, c.body)
		if got := string(bytes.TrimSpace(rr.Body.Bytes())); got != c.want {
			t.Errorf("%s: got %s, want %s", c.name, got, c.want)
		}
	}
}
