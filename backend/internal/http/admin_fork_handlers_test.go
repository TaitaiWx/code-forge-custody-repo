package http

import (
	"net/http"
	"testing"
)

// Admin endpoints + fork + cross-fork PR. Admin endpoints carry the
// strictest privilege boundary; fork creates new repos with implicit
// ownership transfers — both classes of bugs that can corrupt the install
// or silently leak data.

// ---------------- ADMIN AUDIT ----------------

func TestListAuditEvents_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/admin/audit", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon admin audit: %d", status)
	}
}

func TestListAuditEvents_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("GET", "/api/admin/audit", sess, nil)
	if status == http.StatusOK {
		t.Fatalf("non-admin saw audit log: %s", body)
	}
}

func TestListAuditEvents_AdminSucceeds(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	status, body := th.req("GET", "/api/admin/audit", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("admin audit: %d %s", status, body)
	}
	if len(body) == 0 {
		t.Error("empty audit response body")
	}
}

// ---------------- ADMIN REPOS / ACTIVITY ----------------

func TestAdminRepos_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/admin/repos", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon admin repos: %d", status)
	}
}

func TestAdminRepos_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("GET", "/api/admin/repos", sess, nil)
	if status == http.StatusOK {
		t.Errorf("non-admin saw admin repos")
	}
}

func TestAdminRepos_AdminSucceeds(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	status, _ := th.req("GET", "/api/admin/repos", sess, nil)
	if status != http.StatusOK {
		t.Errorf("admin repos: %d", status)
	}
}

func TestAdminActivity_RequiresAdmin(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("rootadm", "adminpass1234", true)
	aliceSess := th.loginAs("alice", "alicepass1234")
	if s, _ := th.req("GET", "/api/admin/activity", aliceSess, nil); s == http.StatusOK {
		t.Errorf("non-admin saw admin activity")
	}
	rootSess := th.loginAs("rootadm", "adminpass1234")
	if s, _ := th.req("GET", "/api/admin/activity", rootSess, nil); s != http.StatusOK {
		t.Errorf("admin activity: %d", s)
	}
}

// ---------------- AUDIT CSV EXPORT ----------------

func TestAuditCSV_RequiresAdmin(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("rootadm", "adminpass1234", true)
	aliceSess := th.loginAs("alice", "alicepass1234")
	if s, _ := th.req("GET", "/api/admin/audit.csv", aliceSess, nil); s == http.StatusOK {
		t.Errorf("non-admin downloaded audit CSV")
	}
	rootSess := th.loginAs("rootadm", "adminpass1234")
	s, body := th.req("GET", "/api/admin/audit.csv", rootSess, nil)
	if s != http.StatusOK {
		t.Errorf("admin audit CSV: %d", s)
	}
	// First line should be a CSV header. Be lenient on exact column names —
	// the test pins the principle (not 5xx, not empty), not the format.
	if len(body) == 0 {
		t.Error("audit CSV empty body")
	}
}

// ---------------- FORK ----------------

func TestFork_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "src", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/src/fork", nil, nil)
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("anon fork succeeded")
	}
}

func TestFork_PrivateRepoNonOwnerRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("bob", "bobpass12345", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "secret", "is_private": true,
	}, nil)
	bobSess := th.loginAs("bob", "bobpass12345")
	status, _ := th.req("POST", "/api/repos/alice/secret/fork", bobSess, nil)
	// Bob can't see the private repo, so the fork must fail (404 or 403).
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("bob forked alice's private repo — leakage")
	}
}

// ---------------- FORK SOURCES ----------------

func TestListForkSources_AnonOnPublic(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "src", "is_private": false,
	}, nil)
	// fork-sources is in the protected group — must require auth.
	status, _ := th.req("GET", "/api/repos/alice/src/fork-sources", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("fork-sources anon: want 401, got %d", status)
	}
}

// ---------------- ADMIN USERS - LIST SHAPE ----------------

// /api/admin/users returns a list — assert shape stability. Customer
// tooling parsing the response would break on a field-name regression.
func TestAdminUsers_ResponseShapeStable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("rootadm", "adminpass1234")
	// Response wraps the user list in an object (e.g. `{ "users": [...] }`).
	// Decode into a general map and find the list array within.
	var out map[string]any
	status := th.reqJSON("GET", "/api/admin/users", sess, nil, &out)
	if status != http.StatusOK {
		t.Fatalf("status: %d", status)
	}
	// Locate the user list — under "users" key conventionally, but be
	// resilient to "items"/etc. by scanning all array values.
	var users []any
	for _, v := range out {
		if arr, ok := v.([]any); ok {
			users = arr
			break
		}
	}
	if len(users) < 2 {
		t.Fatalf("expected at least 2 users, got %d (response: %v)", len(users), out)
	}
	// Required fields on each user row.
	required := []string{"id", "username"}
	for _, u := range users {
		row, ok := u.(map[string]any)
		if !ok {
			t.Errorf("non-object user row: %T %v", u, u)
			continue
		}
		for _, k := range required {
			if _, ok := row[k]; !ok {
				t.Errorf("user row missing %q: %v", k, row)
			}
		}
		// snake_case wire format.
		for k := range row {
			for _, c := range k {
				if c >= 'A' && c <= 'Z' {
					t.Errorf("uppercase key %q in admin user row", k)
					break
				}
			}
		}
	}
}
