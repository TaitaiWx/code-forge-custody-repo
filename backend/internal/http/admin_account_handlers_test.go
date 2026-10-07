package http

import (
	"net/http"
	"net/http/httptest"
	"strconv"
	"strings"
	"sync/atomic"
	"testing"
)

// Coverage push round 23 batch 1: previously-untouched admin + account
// handlers. Each test pins a concrete contract (status code + JSON shape)
// without leaning on the full HTTP server boot or scenarios.sh — it's the
// fast path back to "where exactly did the regression land."

// ---------------- Alerts CRUD (admin) ----------------

func TestUpsertAlert_AdminCreatesAndLists(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")

	// Spin up a webhook receiver for the "test alert" path later.
	var hits int32
	rcv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		atomic.AddInt32(&hits, 1)
		w.WriteHeader(200)
	}))
	defer rcv.Close()

	var out map[string]any
	status := th.reqJSON("POST", "/api/admin/alerts", sess, map[string]any{
		"name":        "ci-queue-depth-warn",
		"metric":      "ci_queue_depth",
		"op":          ">",
		"threshold":   100,
		"webhook_url": rcv.URL,
		"enabled":     true,
	}, &out)
	if status != http.StatusOK {
		t.Fatalf("upsert: %d %v", status, out)
	}
	if _, ok := out["id"]; !ok {
		t.Errorf("upsert response missing id: %v", out)
	}

	// List → must include the just-created alert.
	_, body := th.req("GET", "/api/admin/alerts", sess, nil)
	if !strings.Contains(string(body), "ci-queue-depth-warn") {
		t.Errorf("list missing alert: %s", body)
	}

	// Test alert → fires webhook once.
	idF, _ := out["id"].(float64)
	id := strconv.FormatInt(int64(idF), 10)
	status, body = th.req("POST", "/api/admin/alerts/"+id+"/test", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("test alert: %d %s", status, body)
	}
	if got := atomic.LoadInt32(&hits); got != 1 {
		t.Errorf("test webhook hits: want 1, got %d", got)
	}

	// Delete → 204 + subsequent list missing it.
	status, _ = th.req("DELETE", "/api/admin/alerts/"+id, sess, nil)
	if status != http.StatusNoContent {
		t.Errorf("delete: %d", status)
	}
	_, body = th.req("GET", "/api/admin/alerts", sess, nil)
	if strings.Contains(string(body), "ci-queue-depth-warn") {
		t.Errorf("alert still present after delete: %s", body)
	}
}

func TestUpsertAlert_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("POST", "/api/admin/alerts", sess, map[string]any{
		"name": "x", "metric": "ci_queue_depth", "op": ">", "threshold": 1,
		"webhook_url": "http://localhost",
	})
	if status == http.StatusOK {
		t.Errorf("non-admin upserted alert (%d)", status)
	}
}

func TestDeleteAlert_NotFound(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	status, _ := th.req("DELETE", "/api/admin/alerts/999999", sess, nil)
	if status == http.StatusOK || status == http.StatusNoContent {
		// 999999 doesn't exist; must be a non-success.
		t.Errorf("delete unknown alert: %d", status)
	}
}

func TestTestAlert_UnknownID(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	status, _ := th.req("POST", "/api/admin/alerts/9999/test", sess, nil)
	if status == http.StatusOK {
		t.Errorf("test on unknown alert succeeded: %d", status)
	}
}

// ---------------- Audit sinks CRUD ----------------

func TestAuditSinks_CRUDLifecycle(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")

	// Create.
	var out map[string]any
	status := th.reqJSON("POST", "/api/admin/audit-sinks", sess, map[string]any{
		"kind": "webhook", "target": "https://example.com/audit",
		"enabled": true, "secret": "s3cret", "filter": "user.*",
	}, &out)
	if status != http.StatusCreated {
		t.Fatalf("create sink: %d %v", status, out)
	}
	idF, _ := out["id"].(float64)
	id := strconv.FormatInt(int64(idF), 10)

	// List shows it.
	_, body := th.req("GET", "/api/admin/audit-sinks", sess, nil)
	if !strings.Contains(string(body), "example.com/audit") {
		t.Errorf("list missing sink: %s", body)
	}

	// Update.
	status, _ = th.req("PUT", "/api/admin/audit-sinks/"+id, sess, map[string]any{
		"kind": "webhook", "target": "https://example.com/audit2",
		"enabled": false, "secret": "s3cret", "filter": "user.*",
	})
	if status != http.StatusNoContent {
		t.Errorf("update sink: %d", status)
	}
	_, body = th.req("GET", "/api/admin/audit-sinks", sess, nil)
	if !strings.Contains(string(body), "audit2") {
		t.Errorf("update didn't take effect: %s", body)
	}

	// Delete.
	status, _ = th.req("DELETE", "/api/admin/audit-sinks/"+id, sess, nil)
	if status != http.StatusNoContent {
		t.Errorf("delete sink: %d", status)
	}
}

func TestCreateAuditSink_RejectsUnknownKind(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	status, body := th.req("POST", "/api/admin/audit-sinks", sess, map[string]any{
		"kind": "carrier-pigeon", "target": "x",
	})
	if status != http.StatusBadRequest {
		t.Errorf("unknown kind: want 400, got %d %s", status, body)
	}
}

func TestAuditSinks_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("POST", "/api/admin/audit-sinks", sess, map[string]any{
		"kind": "file", "target": "/tmp/x",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Errorf("non-admin created audit sink (%d)", status)
	}
}

// ---------------- Site-wide 2FA toggle ----------------

func TestSet2FAGlobal_AdminCanToggle(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	status, _ := th.req("PUT", "/api/admin/site/require-2fa", sess, map[string]any{
		"require_2fa": true,
	})
	if status != http.StatusNoContent {
		t.Errorf("admin set 2fa: %d", status)
	}
}

func TestSet2FAGlobal_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("PUT", "/api/admin/site/require-2fa", sess, map[string]any{
		"require_2fa": true,
	})
	if status == http.StatusOK || status == http.StatusNoContent {
		t.Errorf("non-admin set 2fa (%d)", status)
	}
}

// ---------------- Login history ----------------

func TestListMyLoginHistory_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/account/login-history", nil, nil)
	if status == http.StatusOK {
		t.Errorf("anon login history: %d", status)
	}
}

func TestListMyLoginHistory_AuthedReturnsArray(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	// The login itself should appear in history (or at minimum we get an
	// array shape, not null/error).
	status, body := th.req("GET", "/api/account/login-history", sess, nil)
	if status != http.StatusOK {
		t.Errorf("login history: %d %s", status, body)
	}
	if !strings.HasPrefix(strings.TrimSpace(string(body)), "[") {
		t.Errorf("login history not JSON array: %s", body)
	}
}

// ---------------- Sessions ----------------

func TestListSessions_AuthedShowsCurrentField(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("GET", "/api/account/sessions", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("list sessions: %d %s", status, body)
	}
	// Body should mention the "current" field set true for at least one session.
	if !strings.Contains(string(body), `"current":true`) {
		t.Errorf("no current session: %s", body)
	}
}

func TestRevokeOtherSessions_AuthedReturnsCount(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	// Second login → second session row.
	th.loginAs("alice", "alicepass1234")
	status, body := th.req("POST", "/api/account/sessions/revoke-others", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("revoke-others: %d %s", status, body)
	}
	if !strings.Contains(string(body), `"revoked":`) {
		t.Errorf("missing revoked key: %s", body)
	}
}

func TestRevokeSession_PrefixTooShort(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("DELETE", "/api/account/sessions/abc", sess, nil) // <4 chars
	if status != http.StatusBadRequest {
		t.Errorf("short prefix: %d", status)
	}
}

func TestRevokeSession_UnknownPrefix(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("DELETE", "/api/account/sessions/ffffdead", sess, nil)
	if status != http.StatusNotFound {
		t.Errorf("unknown prefix: %d", status)
	}
}

// ---------------- TOTP recovery codes ----------------

func TestGenerateRecoveryCodes_RequiresTOTPEnabled(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	// TOTP not enabled → 400 "enable 2FA first" (the precondition).
	status, body := th.req("POST", "/api/account/totp/recovery-codes", sess, nil)
	if status != http.StatusBadRequest {
		t.Errorf("recovery codes without TOTP: %d %s", status, body)
	}
}

func TestRecoveryCodeStatus_AuthedReturnsCounts(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("GET", "/api/account/totp/recovery-codes", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("status: %d %s", status, body)
	}
	// Both keys must be in the shape clients depend on, even when 0.
	if !strings.Contains(string(body), `"unused":`) {
		t.Errorf("missing unused: %s", body)
	}
	if !strings.Contains(string(body), `"total":`) {
		t.Errorf("missing total: %s", body)
	}
}

func TestRecoveryCodeStatus_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/account/totp/recovery-codes", nil, nil)
	if status == http.StatusOK {
		t.Errorf("anon recovery status: %d", status)
	}
}

// ---------------- Branch protections ----------------

func TestProtections_CRUDLifecycle(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")

	// Repo first.
	th.reqJSON("POST", "/api/repos", sess, map[string]any{"name": "p1", "is_private": false}, nil)

	// Create protection.
	var out map[string]any
	status := th.reqJSON("POST", "/api/repos/alice/p1/protections", sess, map[string]any{
		"pattern": "main", "require_pr": true, "block_force_push": true,
	}, &out)
	if status != http.StatusCreated {
		t.Fatalf("create protection: %d %v", status, out)
	}
	idF, _ := out["id"].(float64)
	id := strconv.FormatInt(int64(idF), 10)

	// List shows it.
	_, body := th.req("GET", "/api/repos/alice/p1/protections", sess, nil)
	if !strings.Contains(string(body), "main") {
		t.Errorf("list missing pattern: %s", body)
	}

	// Delete.
	status, _ = th.req("DELETE", "/api/repos/alice/p1/protections/"+id, sess, nil)
	if status != http.StatusNoContent {
		t.Errorf("delete: %d", status)
	}
}

func TestCreateProtection_RejectsEmptyPattern(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{"name": "p2", "is_private": false}, nil)
	status, _ := th.req("POST", "/api/repos/alice/p2/protections", sess, map[string]any{
		"pattern": "",
	})
	if status != http.StatusBadRequest {
		t.Errorf("empty pattern: %d", status)
	}
}

func TestProtections_NonOwnerRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{"name": "p3", "is_private": false}, nil)

	th.createUser("bob", "bobpass1234567", false)
	bobSess := th.loginAs("bob", "bobpass1234567")
	status, _ := th.req("POST", "/api/repos/alice/p3/protections", bobSess, map[string]any{
		"pattern": "main",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Errorf("non-owner created protection: %d", status)
	}
}

// ---------------- Repo archive toggle ----------------

func TestArchiveToggle_OwnerCanFlipAndUnflip(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{"name": "ar1", "is_private": false}, nil)

	// Archive it.
	var out map[string]any
	status := th.reqJSON("POST", "/api/repos/alice/ar1/archive", sess, map[string]any{"archived": true}, &out)
	if status != http.StatusOK {
		t.Fatalf("archive: %d %v", status, out)
	}
	if archived, _ := out["is_archived"].(bool); !archived {
		t.Errorf("response is_archived=true expected; got %v", out["is_archived"])
	}

	// Unarchive.
	status = th.reqJSON("POST", "/api/repos/alice/ar1/archive", sess, map[string]any{"archived": false}, &out)
	if status != http.StatusOK {
		t.Fatalf("unarchive: %d %v", status, out)
	}
	if archived, _ := out["is_archived"].(bool); archived {
		t.Errorf("response is_archived=false expected; got %v", out["is_archived"])
	}
}

func TestArchiveToggle_NonOwnerRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{"name": "ar2", "is_private": false}, nil)
	th.createUser("bob", "bobpass1234567", false)
	bobSess := th.loginAs("bob", "bobpass1234567")
	status, _ := th.req("POST", "/api/repos/alice/ar2/archive", bobSess, map[string]any{"archived": true})
	if status == http.StatusOK {
		t.Errorf("non-owner archived: %d", status)
	}
}

// ---------------- Org policy ----------------

func TestOrgPolicy_OwnerCanReadAndWrite(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/orgs", sess, map[string]any{"name": "acme", "display_name": "Acme"}, nil)

	// Read.
	status, body := th.req("GET", "/api/orgs/acme/policy", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("get policy: %d %s", status, body)
	}

	// Write.
	status, _ = th.req("PUT", "/api/orgs/acme/policy", sess, map[string]any{
		"require_2fa": true, "allow_public_repos": false,
	})
	if status != http.StatusNoContent {
		t.Errorf("put policy: %d", status)
	}
}

func TestOrgPolicy_NonMemberRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/orgs", aliceSess, map[string]any{"name": "acme2", "display_name": "Acme2"}, nil)

	th.createUser("bob", "bobpass1234567", false)
	bobSess := th.loginAs("bob", "bobpass1234567")
	status, _ := th.req("GET", "/api/orgs/acme2/policy", bobSess, nil)
	if status == http.StatusOK {
		t.Errorf("non-member read org policy: %d", status)
	}
}

func TestOrgPolicy_UnknownOrg(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("GET", "/api/orgs/doesnotexist/policy", sess, nil)
	if status != http.StatusNotFound {
		t.Errorf("unknown org: %d", status)
	}
}
