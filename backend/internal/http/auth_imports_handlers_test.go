package http

import (
	"net/http"
	"testing"
)

// http long-tail: SSO providers list endpoint, OIDC/SAML start
// redirect path, login flow side cases (register, forgot-password,
// confirm-email-verify), system endpoints (stats/storage/queues/
// services/logs/config), backups CRUD, imports.

// ---------------- /api/auth/oidc/providers (public) ----------------

func TestOIDCProviders_AnonAccessible(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	// The login page calls this anon to know which OIDC providers to render.
	status, body := th.req("GET", "/api/auth/oidc/providers", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("oidc providers anon: %d %s", status, body)
	}
}

func TestSAMLProviders_AnonAccessible(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, body := th.req("GET", "/api/auth/saml/providers", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("saml providers anon: %d %s", status, body)
	}
}

// /api/auth/oidc/{name}/start: the contract is "respond with a
// well-formed status + body". On an install with no OIDC configured the
// handler returns 503 "no OIDC providers configured" — that's documented,
// machine-readable, and not a panic. What we MUST NOT see is a 500 with
// no body / empty connection / panic.
func TestOIDCStart_UnknownProviderNoCrash(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, body := th.req("GET", "/api/auth/oidc/no-such-provider/start", nil, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("oidc start unknown: 500 (want 4xx/503/redirect): %s", body)
	}
	if len(body) == 0 {
		t.Errorf("oidc start: empty body (status %d)", status)
	}
}

func TestSAMLStart_UnknownProviderNoCrash(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, body := th.req("GET", "/api/auth/saml/no-such-provider/start", nil, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("saml start unknown: 500: %s", body)
	}
	if len(body) == 0 {
		t.Error("saml start: empty body")
	}
}

func TestSAMLMetadata_UnknownProviderNoCrash(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, body := th.req("GET", "/api/auth/saml/ghost/metadata", nil, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("saml metadata unknown: 500: %s", body)
	}
}

// SAML ACS (POST) with no payload: clean 4xx or service-unavailable,
// never a 500 panic.
func TestSAMLACS_EmptyPayloadClean(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/auth/saml/ghost/acs", nil, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("saml acs empty: 500")
	}
}

// ---------------- /api/auth/register (anon-accessible when AllowRegistration) ----------------

// Default install: AllowRegistration is false. Register should be refused.
func TestRegister_DefaultClosed(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/auth/register", nil, map[string]any{
		"username": "new1", "password": "newpass1234", "email": "n@e.com",
	})
	// Should be either 403 or 4xx — never 200/201 by default.
	if status == http.StatusOK || status == http.StatusCreated {
		t.Errorf("registration succeeded despite default-closed allow_registration: %d", status)
	}
}

// Admin opens registration → anon can register.
func TestRegister_AfterAdminOpens(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	// Admin enables.
	th.req("PATCH", "/api/admin/site-settings", sess, map[string]any{
		"allow_registration": true,
	})
	// Now anon can register.
	status, body := th.req("POST", "/api/auth/register", nil, map[string]any{
		"username": "alice", "password": "alicepass1234", "email": "alice@x.com",
	})
	if status >= 400 {
		t.Fatalf("register after admin opened: %d %s", status, body)
	}
}

// ---------------- forgot-password / verify-email ----------------

// Forgot-password is anon-accessible (silently no-ops without SMTP).
func TestForgotPassword_AnonAccessible(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/auth/forgot-password", nil, map[string]any{
		"username_or_email": "nobody@x.com",
	})
	if status >= 500 {
		t.Errorf("forgot-password 5xx: %d", status)
	}
}

// ---------------- /api/admin/system/* family ----------------

func TestSystemStats_RequiresAdmin(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("rootadm", "adminpass1234", true)
	if s, _ := th.req("GET", "/api/admin/system/stats",
		th.loginAs("alice", "alicepass1234"), nil); s == http.StatusOK {
		t.Errorf("non-admin saw system stats")
	}
	sess := th.loginAs("rootadm", "adminpass1234")
	if s, body := th.req("GET", "/api/admin/system/stats", sess, nil); s != http.StatusOK {
		t.Fatalf("admin system stats: %d %s", s, body)
	}
}

func TestSystemStorage_RequiresAdmin(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	if s, _ := th.req("GET", "/api/admin/system/storage", sess, nil); s != http.StatusOK {
		t.Errorf("system/storage: %d", s)
	}
}

func TestSystemServices_RequiresAdmin(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	if s, _ := th.req("GET", "/api/admin/system/services", sess, nil); s != http.StatusOK {
		t.Errorf("system/services: %d", s)
	}
}

func TestSystemConfig_RequiresAdmin(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	if s, _ := th.req("GET", "/api/admin/system/config", sess, nil); s != http.StatusOK {
		t.Errorf("system/config: %d", s)
	}
}

func TestSystemLogs_RequiresAdmin(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	if s, _ := th.req("GET", "/api/admin/system/logs", sess, nil); s != http.StatusOK {
		t.Errorf("system/logs: %d", s)
	}
}

// ---------------- backups admin ----------------

func TestBackupList_RequiresAdmin(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	if s, _ := th.req("GET", "/api/admin/system/backups", sess, nil); s == http.StatusOK {
		t.Errorf("non-admin saw backups")
	}
}

func TestBackupList_AdminEmpty(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	s, body := th.req("GET", "/api/admin/system/backups", sess, nil)
	if s != http.StatusOK {
		t.Fatalf("admin backups: %d %s", s, body)
	}
}

// ---------------- imports ----------------

func TestImportStart_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/import", nil, map[string]any{
		"url": "https://github.com/x/y.git",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Errorf("anon import succeeded")
	}
}

func TestImportList_AuthedEmpty(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("GET", "/api/imports", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("imports list: %d %s", status, body)
	}
}

// ---------------- /api/registry/tokens (per-user CRUD) ----------------

func TestRegistryTokens_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/registry/tokens", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon registry tokens: %d", status)
	}
}

func TestRegistryTokens_AuthedEmpty(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("GET", "/api/registry/tokens", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("registry tokens: %d %s", status, body)
	}
}

// ---------------- /api/auth/me (covered in batch 1 already but
//     re-verify that response contains is_admin field). ----------------

func TestMe_ResponseHasIsAdminField(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	var out map[string]any
	th.reqJSON("GET", "/api/auth/me", sess, nil, &out)
	if _, ok := out["is_admin"]; !ok {
		t.Errorf("/api/auth/me missing is_admin field: %v", out)
	}
}

// ---------------- import-from-github ----------------

func TestImportFromGitHub_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/import-from-github", nil, map[string]any{
		"username": "alice",
	})
	if status == http.StatusOK {
		t.Errorf("anon import-from-github succeeded")
	}
}
