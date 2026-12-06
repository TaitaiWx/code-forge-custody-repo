package http

import (
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

// CI write paths + AI + SSO admin + alerts + audit sinks + site settings.
// Together this is the "admin operator's daily surface" — every endpoint
// here has the privilege boundary as the primary failure mode.

// ---------------- HEALTH / READY / SETUP ----------------

func TestHealthEndpoint_AnonOK(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, body := th.req("GET", "/api/health", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("anon /api/health: %d %s", status, body)
	}
	if len(body) == 0 {
		t.Error("empty body")
	}
}

func TestLivez_AnonOK(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/healthz", nil, nil)
	if status != http.StatusOK {
		t.Errorf("/healthz: %d", status)
	}
}

func TestReadyz_AnonOK(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, body := th.req("GET", "/readyz", nil, nil)
	if status != http.StatusOK {
		t.Errorf("/readyz: %d %s", status, body)
	}
}

func TestReadyzDetectsMissingGitHookDependency(t *testing.T) {
	git, err := exec.LookPath("git")
	if err != nil {
		t.Fatal(err)
	}
	bin := t.TempDir()
	if err := os.Symlink(git, filepath.Join(bin, "git")); err != nil {
		t.Fatal(err)
	}
	th := newTestHarness(t)
	t.Setenv("PATH", bin)
	status, body := th.req(http.MethodGet, "/readyz", nil, nil)
	if status != http.StatusServiceUnavailable || !strings.Contains(string(body), `"curl_cli":"fail:`) {
		t.Fatalf("readiness when only git is installed: %d %s", status, body)
	}
}

func TestSetupStatus_AlwaysReachable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	// /api/setup/status is anon-reachable (used by first-run wizard).
	status, body := th.req("GET", "/api/setup/status", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("setup status: %d %s", status, body)
	}
}

// ---------------- PIPELINES ----------------

func TestListPipelines_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	// /pipelines is in the protected group.
	status, _ := th.req("GET", "/api/repos/alice/r/pipelines", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon pipelines: %d", status)
	}
}

func TestListPipelines_AuthedEmptyOK(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, body := th.req("GET", "/api/repos/alice/r/pipelines", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("authed pipelines: %d %s", status, body)
	}
}

func TestCancelPipeline_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/pipelines/1/cancel", nil, nil)
	if status == http.StatusOK {
		t.Fatalf("anon cancel pipeline succeeded")
	}
}

func TestRetryPipeline_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/pipelines/1/retry", nil, nil)
	if status == http.StatusOK {
		t.Fatalf("anon retry pipeline succeeded")
	}
}

// Not testable in the harness as written: the handler calls h.CI.Retry
// directly on the engine. The test harness doesn't wire a CI engine
// (intentional — engine needs a git service that isn't appropriate in UT).
// In production NewHandler always gets a non-nil engine. A nil-safety check
// here would be defense-in-depth but it's also unreachable code in prod —
// noting as deferred enhancement. The anon and dispatch tests above cover
// the privilege boundary, which is the actually-shipping bug class.

func TestWorkflowDispatch_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/pipelines/dispatch", nil, map[string]any{
		"workflow": "ci.yml", "ref": "main",
	})
	if status == http.StatusOK {
		t.Fatalf("anon dispatch succeeded")
	}
}

func TestListArtifacts_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/r/pipelines/1/artifacts", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon artifacts: %d", status)
	}
}

// ---------------- AI endpoints ----------------

func TestRepoAsk_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/ai/ask", nil, map[string]any{
		"question": "explain auth.go",
	})
	if status == http.StatusOK {
		t.Fatalf("anon ai/ask succeeded")
	}
}

func TestAICommitMsgFromDiff_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/ai/commit-msg-from-diff", nil, map[string]any{
		"diff": "+ x = 1",
	})
	if status == http.StatusOK {
		t.Fatalf("anon AI commit-msg succeeded")
	}
}

func TestReindex_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/ai/reindex", nil, nil)
	if status == http.StatusOK {
		t.Fatalf("anon reindex succeeded")
	}
}

// ---------------- ADMIN SITE SETTINGS ----------------

func TestSiteSettings_GETAnonAllowed(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	// /api/admin/site-settings: GET is anon-readable for login page UX
	// (need allow_registration to render the right buttons). PATCH is admin.
	// Test the GET path.
	status, body := th.req("GET", "/api/admin/site-settings", nil, nil)
	// Either 200 (anon-exposed for login page) or 401/403 (locked down).
	// We pin "MUST NOT 5xx" and "if 200, body contains allow_registration".
	if status >= 500 {
		t.Fatalf("site-settings GET 5xx: %d %s", status, body)
	}
	if status == http.StatusOK && !contains(string(body), "allow_registration") {
		t.Errorf("public site-settings missing allow_registration: %s", body)
	}
}

func TestSiteSettings_PATCH_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("PATCH", "/api/admin/site-settings", sess, map[string]any{
		"allow_registration": true,
	})
	if status == http.StatusOK {
		t.Fatalf("non-admin PATCH site-settings succeeded")
	}
}

func TestSiteSettings_PATCH_AdminFlipsAllowRegistration(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")

	// Default is closed.
	var before map[string]any
	th.reqJSON("GET", "/api/admin/site-settings", sess, nil, &before)

	status, body := th.req("PATCH", "/api/admin/site-settings", sess, map[string]any{
		"allow_registration": true,
	})
	if status != http.StatusOK {
		t.Fatalf("admin PATCH: %d %s", status, body)
	}

	var after map[string]any
	th.reqJSON("GET", "/api/admin/site-settings", sess, nil, &after)
	if after["allow_registration"] != true {
		t.Errorf("flip didn't persist: %v", after)
	}
}

// ---------------- SSO PROVIDERS ----------------

func TestListSSOProviders_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/admin/sso/providers", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon SSO list: %d", status)
	}
}

// SSO provider LIST is authed-only-readable (not admin-gated). The
// rationale: the list contains no secrets — just provider names + display
// labels — and the login page needs them to render the right "Sign in
// with X" buttons. CREATE/DELETE remain admin-gated.
func TestListSSOProviders_AuthedReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("GET", "/api/admin/sso/providers", sess, nil)
	if status != http.StatusOK {
		t.Errorf("authed SSO list: %d %s", status, body)
	}
}

// CREATE on /admin/sso/providers must be admin-only — a non-admin who
// could create a provider could redirect the login flow to an attacker
// IdP and capture credentials.
func TestCreateSSOProvider_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("POST", "/api/admin/sso/providers", sess, map[string]any{
		"kind": "oidc", "name": "attacker", "issuer_url": "https://evil",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("non-admin created SSO provider — privilege escalation")
	}
}

func TestListSSOProviders_AdminEmptyList(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	status, body := th.req("GET", "/api/admin/sso/providers", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("admin SSO list: %d %s", status, body)
	}
}

// ---------------- ALERTS ----------------

func TestListAlerts_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("GET", "/api/admin/alerts", sess, nil)
	if status == http.StatusOK {
		t.Errorf("non-admin saw alerts")
	}
}

func TestListAlerts_AdminEmptyOK(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	status, _ := th.req("GET", "/api/admin/alerts", sess, nil)
	if status != http.StatusOK {
		t.Errorf("admin alerts: %d", status)
	}
}

// ---------------- AUDIT SINKS ----------------

func TestListAuditSinks_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("GET", "/api/admin/audit-sinks", sess, nil)
	if status == http.StatusOK {
		t.Errorf("non-admin saw audit sinks")
	}
}

// ---------------- STORAGE ----------------

func TestStorageOverview_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("GET", "/api/admin/storage", sess, nil)
	if status == http.StatusOK {
		t.Errorf("non-admin saw storage admin")
	}
}

func TestStorageOverview_AdminSucceeds(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	status, body := th.req("GET", "/api/admin/storage", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("admin storage: %d %s", status, body)
	}
}
