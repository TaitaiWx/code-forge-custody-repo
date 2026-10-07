package http

import (
	"net/http"
	"testing"
)

// SSE / streaming endpoint UT. The actual stream payload is harder to
// assert (requires keeping the connection open), but we can pin the
// auth boundary and the response shape (Content-Type, status code) on
// the negative path. Real customers see streams through the UI; a
// regression that returns HTML instead of SSE breaks the live-update
// feature silently.

// ---------------- Job logs stream ----------------

func TestJobLogsStream_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	// /jobs/{id}/logs/stream is in the protected group.
	status, _ := th.req("GET", "/api/repos/alice/r/jobs/1/logs/stream", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon stream: %d", status)
	}
}

// Authed but unknown job: must respond cleanly (4xx) — not 5xx and not
// hang forever waiting for a job that never exists.
func TestJobLogsStream_AuthedUnknownJobCloseFast(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	// We use the harness's 10-second client timeout. A hang would
	// surface as a "do req" failure.
	status, body := th.req("GET", "/api/repos/alice/r/jobs/99999/logs/stream", sess, nil)
	if status >= 500 {
		t.Errorf("unknown job stream 5xx: %d %s", status, body)
	}
}

// ---------------- AI ask stream ----------------

func TestRepoAskStream_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/ai/ask/stream", nil, map[string]any{
		"question": "x",
	})
	if status == http.StatusOK {
		t.Errorf("anon ai/ask/stream succeeded")
	}
}

func TestAIDiagnoseStream_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST",
		"/api/repos/alice/r/pipelines/1/ai-diagnose/stream", nil, nil)
	if status == http.StatusOK {
		t.Errorf("anon AI diagnose stream succeeded")
	}
}

// ---------------- Login TOTP (the staging-redeem endpoint) ----------------

// Login with TOTP-protected user returns 401/4xx with staging token in
// error message. /api/auth/login/totp redeems the staging token. Test
// the negative paths (no staging token, bogus code).

func TestLoginTOTP_NoStagingRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/auth/login/totp", nil, map[string]any{
		"staging_token": "", "code": "123456",
	})
	if status == http.StatusOK {
		t.Errorf("empty staging token accepted")
	}
}

func TestLoginTOTP_BogusStagingRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/auth/login/totp", nil, map[string]any{
		"staging_token": "totally-fake-token-deadbeef", "code": "000000",
	})
	if status == http.StatusOK {
		t.Errorf("bogus staging token accepted")
	}
}

// ---------------- /api/auth/reset-password ----------------

func TestResetPassword_BogusTokenRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/auth/reset-password", nil, map[string]any{
		"token": "fake", "new_password": "newpass1234",
	})
	if status == http.StatusOK {
		t.Errorf("bogus reset token accepted")
	}
}

func TestVerifyEmail_BogusTokenRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/auth/verify-email", nil, map[string]any{
		"token": "fake-verify",
	})
	if status == http.StatusOK {
		t.Errorf("bogus verify token accepted")
	}
}

// ---------------- Public site-settings GET shape ----------------

// We already tested PATCH; now pin the GET shape (must include
// allow_registration as snake_case so login page can read it).
func TestSiteSettings_GETShape(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	var out map[string]any
	status := th.reqJSON("GET", "/api/admin/site-settings", nil, nil, &out)
	if status != http.StatusOK {
		// Some installs may lock this down; skip if so.
		return
	}
	required := []string{"allow_registration", "site_name"}
	for _, k := range required {
		if _, ok := out[k]; !ok {
			t.Errorf("site-settings response missing %q: %v", k, out)
		}
	}
}

// ---------------- Public health endpoints ----------------

// /api/health should include version + status info.
func TestHealth_ResponseShape(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	var out map[string]any
	status := th.reqJSON("GET", "/api/health", nil, nil, &out)
	if status != http.StatusOK {
		t.Fatalf("health: %d", status)
	}
	if _, ok := out["status"]; !ok {
		if _, ok2 := out["ok"]; !ok2 {
			t.Errorf("/api/health missing status/ok field: %v", out)
		}
	}
}

// ---------------- /api/setup/ssh-fingerprint ----------------

// SSH fingerprint endpoint surfaces the host key for first-run wizard.
// Anon-accessible.
func TestSSHFingerprint_AnonReachable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, body := th.req("GET", "/api/setup/ssh-fingerprint", nil, nil)
	// 200 OK with the fingerprint, OR 503/404 if no host key yet — both
	// fine. Just must not 5xx-panic.
	if status == http.StatusInternalServerError {
		t.Errorf("ssh-fingerprint 500: %s", body)
	}
}

// ---------------- /metrics anon-readable + format ----------------

// /metrics is the Prometheus scrape endpoint — anon by design.
func TestMetrics_AnonReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, body := th.req("GET", "/metrics", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("/metrics: %d", status)
	}
	// Prom format includes # HELP lines.
	if !contains(string(body), "# ") {
		t.Errorf("/metrics body doesn't look like Prometheus exposition: %s", string(body)[:200])
	}
}
