package http

import (
	"bytes"
	"encoding/json"
	"io"
	"net/http"
	"testing"
)

// Deployments + environments + runner protocol + diagnoses + job logs.
// These use newTestHarnessWithCI so the engine is wired (Enqueue,
// VerifyJobToken paths run). No engine.Start() — no real subprocesses.

// ---------------- ENVIRONMENTS ----------------

func TestListEnvironments_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/r/environments", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon environments: %d", status)
	}
}

func TestListEnvironments_OwnerEmptyOK(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, body := th.req("GET", "/api/repos/alice/r/environments", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("environments list: %d %s", status, body)
	}
}

func TestCreateEnvironment_OwnerSucceeds(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, body := th.req("POST", "/api/repos/alice/r/environments", sess, map[string]any{
		"name": "production",
	})
	if status >= 400 {
		t.Fatalf("create env: %d %s", status, body)
	}
	// GET returns an array of { environment: {...} } objects.
	_, listBody := th.req("GET", "/api/repos/alice/r/environments", sess, nil)
	if !contains(string(listBody), "production") {
		t.Errorf("env not in list body: %s", listBody)
	}
}

func TestCreateEnvironment_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/environments", nil, map[string]any{
		"name": "production",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("anon created env")
	}
}

// ---------------- DEPLOYMENTS ----------------

func TestListDeployments_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/r/deployments", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon deployments: %d", status)
	}
}

func TestListDeployments_OwnerEmptyOK(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, body := th.req("GET", "/api/repos/alice/r/deployments", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("deployments list: %d %s", status, body)
	}
}

// Approve / reject a nonexistent deployment must 4xx, not crash.
func TestApproveDeployment_NonExistentClean(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, body := th.req("POST", "/api/repos/alice/r/deployments/99999/approve", sess, nil)
	if status >= 500 {
		t.Errorf("approve nonexistent deployment 5xx: %d %s", status, body)
	}
}

func TestRejectDeployment_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	status, _ := th.req("POST", "/api/repos/admin/x/deployments/1/reject", nil, nil)
	if status == http.StatusOK {
		t.Errorf("anon reject succeeded")
	}
}

// ---------------- RUNNERS (admin CRUD) ----------------

func TestCreateRunner_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	status, _ := th.req("POST", "/api/runners", nil, map[string]any{
		"name": "build-1", "labels": "linux,docker",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Errorf("anon create runner succeeded")
	}
}

func TestCreateRunner_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("POST", "/api/runners", sess, map[string]any{
		"name": "build-1", "labels": "linux",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Errorf("non-admin created runner")
	}
}

func TestListRunners_AdminEmptyOK(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	status, body := th.req("GET", "/api/runners", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("admin runners: %d %s", status, body)
	}
}

func TestListRunners_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("GET", "/api/runners", sess, nil)
	if status == http.StatusOK {
		t.Errorf("non-admin saw runners list")
	}
}

func TestDeleteRunner_AdminPathClean(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("rootadm", "adminpass1234", true)
	sess := th.loginAs("rootadm", "adminpass1234")
	// Delete nonexistent — must not 5xx.
	status, body := th.req("DELETE", "/api/runners/99999", sess, nil)
	if status >= 500 {
		t.Errorf("delete nonexistent runner 5xx: %d %s", status, body)
	}
}

// ---------------- RUNNER PROTOCOL (anonymous, token-auth) ----------------

// Heartbeat with no auth token: must be 4xx clean.
func TestRunnerHeartbeat_NoAuthRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	status, _ := th.req("POST", "/api/runners/heartbeat", nil, map[string]any{})
	if status == http.StatusOK {
		t.Errorf("runner heartbeat with no auth succeeded")
	}
}

func TestRunnerClaim_NoAuthRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	status, _ := th.req("POST", "/api/runners/claim", nil, map[string]any{
		"labels": []string{"linux"},
	})
	if status == http.StatusOK {
		t.Errorf("runner claim with no auth succeeded")
	}
}

func TestRunnerJobLog_BogusTokenRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	// Bogus auth header should be rejected; engine's VerifyJobToken
	// returns 0 for unknown, handler must 401/403.
	body := map[string]any{"stream": "stdout", "line": "hello"}
	r, _ := http.NewRequest("POST", th.srv.URL+"/api/runners/jobs/1/log", jsonReader(body))
	r.Header.Set("Content-Type", "application/json")
	r.Header.Set("Authorization", "Bearer obviously-not-a-real-token")
	resp, err := http.DefaultClient.Do(r)
	if err != nil {
		t.Fatalf("do: %v", err)
	}
	defer resp.Body.Close()
	if resp.StatusCode == http.StatusOK {
		t.Errorf("bogus token accepted")
	}
}

// ---------------- DIAGNOSES ----------------

func TestListPipelineDiagnoses_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/r/pipelines/1/diagnoses", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon diagnoses: %d", status)
	}
}

// AI diagnose: anon refused (it's a write/expensive operation).
func TestAIDiagnose_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/pipelines/1/ai-diagnose", nil, nil)
	if status == http.StatusOK {
		t.Errorf("anon AI diagnose succeeded")
	}
}

// ---------------- JOB LOGS ----------------

func TestJobLogs_AnonOnPublicCleanlyHandled(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	// /jobs/{id}/logs is in the protected group — anon must be refused.
	status, _ := th.req("GET", "/api/repos/alice/r/jobs/1/logs", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon job logs: %d", status)
	}
}

func TestJobLogs_AuthedUnknownJobNoCrash(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	// Asking for logs on a job that doesn't exist: must not 5xx.
	status, body := th.req("GET", "/api/repos/alice/r/jobs/9999/logs", sess, nil)
	if status >= 500 {
		t.Errorf("job logs unknown id: 5xx %d %s", status, body)
	}
}

// jsonReader builds an io.Reader from any JSON-encodable value.
func jsonReader(v any) io.Reader {
	buf, _ := json.Marshal(v)
	return bytes.NewReader(buf)
}

// toJSONString re-marshals a value to JSON for substring checks.
func toJSONString(v any) string {
	b, _ := json.Marshal(v)
	return string(b)
}
