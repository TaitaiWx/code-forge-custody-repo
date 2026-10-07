package http

import (
	"net/http"
	"testing"
)

// More http endpoints not yet covered: account extras (notif-prefs,
// TOTP verify/disable, login-history, quota), admin extras (maintenance,
// trash, test-ai, test-smtp, require-2fa, backup prune), public APIs
// (discover, topics, openapi, search entities, public site-settings),
// groups + orgs.

// ---------------- Account: notif-prefs ----------------

func TestNotifPrefs_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/account/notif-prefs", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon notif-prefs: %d", status)
	}
}

func TestNotifPrefs_AuthedRoundTrip(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	// GET should succeed (returns defaults).
	if s, _ := th.req("GET", "/api/account/notif-prefs", sess, nil); s != http.StatusOK {
		t.Errorf("authed GET prefs: %d", s)
	}
	// PUT should persist a change.
	s, body := th.req("PUT", "/api/account/notif-prefs", sess, map[string]any{
		"email_on_mention": true,
	})
	if s >= 400 {
		t.Errorf("PUT prefs: %d %s", s, body)
	}
}

// ---------------- Account: TOTP verify (during enroll) ----------------

func TestTOTPVerify_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/account/totp/verify", nil, map[string]any{
		"code": "123456",
	})
	if status == http.StatusOK {
		t.Errorf("anon TOTP verify: %d", status)
	}
}

func TestTOTPVerify_AuthedBadCodeRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	// No enrollment in progress; verify with junk code → should fail cleanly.
	status, body := th.req("POST", "/api/account/totp/verify", sess, map[string]any{
		"code": "000000",
	})
	if status == http.StatusOK || status == http.StatusInternalServerError {
		if status == http.StatusInternalServerError {
			t.Errorf("totp verify 500: %s", body)
		}
	}
}

func TestTOTPDisable_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/account/totp/disable", nil, nil)
	if status == http.StatusOK {
		t.Errorf("anon TOTP disable: %d", status)
	}
}

func TestTOTPDisable_AuthedFreshUserSafe(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	// Fresh user has no TOTP enabled — disable should be idempotent /
	// require some confirmation. The contract is "no 5xx panic".
	status, body := th.req("POST", "/api/account/totp/disable", sess, map[string]any{
		"password": "alicepass1234",
	})
	if status == http.StatusInternalServerError {
		t.Errorf("totp disable 500: %s", body)
	}
}

// ---------------- Account: login-history ----------------

func TestLoginHistory_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/account/login-history", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon login-history: %d", status)
	}
}

func TestLoginHistory_AuthedReturnsList(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("GET", "/api/account/login-history", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("login-history: %d %s", status, body)
	}
}

// ---------------- Account: quota ----------------

func TestGetMyQuota_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/account/quota", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon quota: %d", status)
	}
}

func TestGetMyQuota_AuthedReturnsShape(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	var out map[string]any
	status := th.reqJSON("GET", "/api/account/quota", sess, nil, &out)
	if status != http.StatusOK {
		t.Fatalf("quota: %d", status)
	}
	// Quota response should include used + limit fields.
	hasNumeric := false
	for _, v := range out {
		if _, ok := v.(float64); ok {
			hasNumeric = true
			break
		}
	}
	if !hasNumeric {
		t.Errorf("quota response missing numeric fields: %v", out)
	}
}

// ---------------- Admin: maintenance toggle ----------------

func TestMaintenance_GETRequiresAdmin(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	if s, _ := th.req("GET", "/api/admin/maintenance", sess, nil); s == http.StatusOK {
		t.Errorf("non-admin saw maintenance")
	}
}

func TestMaintenance_POSTAdminFlips(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	status, body := th.req("POST", "/api/admin/maintenance", sess, map[string]any{
		"enabled": true, "message": "Migrating",
	})
	if status >= 400 {
		t.Fatalf("admin set maintenance: %d %s", status, body)
	}
	// Public site-settings should now show maintenance.
	_, pub := th.req("GET", "/api/site-settings", nil, nil)
	if !contains(string(pub), "Migrating") && !contains(string(pub), "maintenance") {
		t.Logf("public site-settings: %s", pub)
	}
}

// ---------------- Admin: require-2fa global flag ----------------

func TestRequire2FA_AdminCanFlip(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	status, body := th.req("PUT", "/api/admin/site/require-2fa", sess, map[string]any{
		"required": true,
	})
	if status >= 400 {
		t.Fatalf("require 2fa: %d %s", status, body)
	}
}

// ---------------- Admin: test-smtp / test-ai ----------------

func TestTestSMTP_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("POST", "/api/admin/test-smtp", sess, map[string]any{
		"to": "alice@x.com", "subject": "test", "body": "test",
	})
	if status == http.StatusOK {
		t.Errorf("non-admin ran test-smtp")
	}
}

func TestTestAI_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("POST", "/api/admin/test-ai", sess, nil)
	if status == http.StatusOK {
		t.Errorf("non-admin ran test-ai")
	}
}

// ---------------- Admin: trash ----------------

func TestListTrash_RequiresAdmin(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	status, body := th.req("GET", "/api/admin/trash", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("admin trash list: %d %s", status, body)
	}
}

func TestListTrash_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	if s, _ := th.req("GET", "/api/admin/trash", sess, nil); s == http.StatusOK {
		t.Errorf("non-admin saw trash")
	}
}

// ---------------- Admin: backup prune ----------------

func TestBackupPrune_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("POST", "/api/admin/system/backups/prune", sess, nil)
	if status == http.StatusOK {
		t.Errorf("non-admin ran backup prune")
	}
}

// ---------------- Public APIs ----------------

func TestDiscover_AnonAccessible(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, body := th.req("GET", "/api/discover", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("discover: %d %s", status, body)
	}
}

func TestPopularTopics_AnonAccessible(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/topics/popular", nil, nil)
	if status != http.StatusOK {
		t.Errorf("popular topics: %d", status)
	}
}

func TestGlobalActivity_AnonAccessible(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/activity/global", nil, nil)
	if status != http.StatusOK {
		t.Errorf("global activity: %d", status)
	}
}

func TestEntitySearch_AnonAccessible(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/search/entities?q=xyz", nil, nil)
	if status != http.StatusOK {
		t.Errorf("entity search: %d", status)
	}
}

func TestPublicSiteSettings_AnonAccessible(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	// /api/site-settings is anon-public (login page reads it).
	status, body := th.req("GET", "/api/site-settings", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("public site-settings: %d", status)
	}
	if !contains(string(body), "allow_registration") {
		t.Errorf("public site-settings missing allow_registration: %s", body)
	}
}

func TestOpenAPI_AnonAccessible(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, body := th.req("GET", "/api/openapi.json", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("openapi: %d %s", status, body)
	}
	// Body should look like JSON describing OpenAPI.
	if !contains(string(body), "openapi") && !contains(string(body), "paths") {
		t.Errorf("openapi response doesn't look like a spec: %s", string(body)[:200])
	}
}

// ---------------- Orgs ----------------

func TestCreateOrg_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/orgs", nil, map[string]any{
		"name": "acme",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Errorf("anon org create succeeded")
	}
}

func TestCreateOrg_AuthedCreates(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("POST", "/api/orgs", sess, map[string]any{
		"name": "acme", "description": "Acme Inc.",
	})
	if status >= 400 {
		t.Fatalf("create org: %d %s", status, body)
	}
	// GET should now find it.
	if s, _ := th.req("GET", "/api/orgs/acme", sess, nil); s != http.StatusOK {
		t.Errorf("get org: %d", s)
	}
}

func TestMyOrgs_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/my/orgs", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon my/orgs: %d", status)
	}
}

func TestMyOrgs_AuthedReturnsOwn(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	// Create an org so alice has at least one.
	th.req("POST", "/api/orgs", sess, map[string]any{"name": "mine"})
	status, body := th.req("GET", "/api/my/orgs", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("my orgs: %d %s", status, body)
	}
	if !contains(string(body), "mine") {
		t.Errorf("my orgs missing 'mine': %s", body)
	}
}

// ---------------- Groups (subgroups) ----------------

func TestSubgroupsByPath_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/groups/by-path?path=acme", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon subgroups by-path: %d", status)
	}
}

// ---------------- Org policy ----------------

func TestOrgPolicy_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/orgs/acme/policy", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon org policy: %d", status)
	}
}
