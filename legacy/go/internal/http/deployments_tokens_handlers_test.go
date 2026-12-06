package http

import (
	"net/http"
	"strconv"
	"strings"
	"testing"
)

// Round 28 batch 2: cover the deployments, environments, and user-
// token (PAT) handlers. Previously 0%-covered handlers in
// api_deployments.go + api_tokens.go.

// ---------------- Environments CRUD ----------------

func TestListEnvironments_OwnerEmptyOKShapeCheck(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "envs1", "is_private": false,
	}, nil)

	status, body := th.req("GET", "/api/repos/alice/envs1/environments", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("list envs: %d %s", status, body)
	}
	// Body must be a JSON array (possibly empty).
	if !strings.HasPrefix(strings.TrimSpace(string(body)), "[") {
		t.Errorf("not JSON array: %s", body)
	}
}

func TestCreateOrUpdateEnvironment_Roundtrip(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "envs2", "is_private": false,
	}, nil)

	var out map[string]any
	status := th.reqJSON("POST", "/api/repos/alice/envs2/environments", sess, map[string]any{
		"name":             "production",
		"url":              "https://prod.example.com",
		"description":      "Live traffic",
		"require_approval": true,
		"branch_pattern":   "main",
	}, &out)
	if status != http.StatusOK {
		t.Fatalf("upsert: %d %v", status, out)
	}
	// Upsert: a second call updates the existing env.
	status = th.reqJSON("POST", "/api/repos/alice/envs2/environments", sess, map[string]any{
		"name":        "production",
		"description": "Updated",
	}, &out)
	if status != http.StatusOK {
		t.Errorf("update existing: %d", status)
	}
}

func TestCreateEnvironment_EmptyNameRejected(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "envs3", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/envs3/environments", sess, map[string]any{
		"name": "",
	})
	if status != http.StatusBadRequest {
		t.Errorf("empty name: %d", status)
	}
}

func TestCreateEnvironment_BadJSON(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "envs4", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/envs4/environments", sess, "garbage")
	if status != http.StatusBadRequest {
		t.Errorf("bad json: %d", status)
	}
}

func TestCreateEnvironment_NonOwnerRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "envs5", "is_private": false,
	}, nil)
	th.createUser("bob", "bobpass1234567", false)
	bobSess := th.loginAs("bob", "bobpass1234567")
	status, _ := th.req("POST", "/api/repos/alice/envs5/environments", bobSess, map[string]any{
		"name": "prod",
	})
	if status == http.StatusOK {
		t.Errorf("non-owner created env: %d", status)
	}
}

func TestDeleteEnvironment_Roundtrip(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "envs6", "is_private": false,
	}, nil)
	th.reqJSON("POST", "/api/repos/alice/envs6/environments", sess, map[string]any{
		"name": "staging",
	}, nil)
	status, _ := th.req("DELETE", "/api/repos/alice/envs6/environments/staging", sess, nil)
	if status != http.StatusNoContent {
		t.Errorf("delete: %d", status)
	}
}

func TestDeleteEnvironment_UnknownReturns404(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "envs7", "is_private": false,
	}, nil)
	status, _ := th.req("DELETE", "/api/repos/alice/envs7/environments/nope", sess, nil)
	if status != http.StatusNotFound {
		t.Errorf("unknown env: %d", status)
	}
}

// ---------------- Deployments ----------------

func TestCreateDeployment_Roundtrip(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "dep1", "is_private": false,
	}, nil)
	th.reqJSON("POST", "/api/repos/alice/dep1/environments", sess, map[string]any{
		"name": "production",
	}, nil)

	var out map[string]any
	status := th.reqJSON("POST",
		"/api/repos/alice/dep1/environments/production/deployments", sess,
		map[string]any{
			"commit_sha":  "abc1234",
			"branch":      "main",
			"description": "release v1",
		}, &out)
	if status != http.StatusOK && status != http.StatusCreated {
		t.Fatalf("create deployment: %d %v", status, out)
	}
}

func TestCreateDeployment_MissingCommitSHA(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "dep2", "is_private": false,
	}, nil)
	th.reqJSON("POST", "/api/repos/alice/dep2/environments", sess, map[string]any{
		"name": "production",
	}, nil)
	status, _ := th.req("POST",
		"/api/repos/alice/dep2/environments/production/deployments", sess,
		map[string]any{
			"commit_sha": "",
		})
	if status != http.StatusBadRequest {
		t.Errorf("empty commit_sha: %d", status)
	}
}

func TestCreateDeployment_UnknownEnv(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "dep3", "is_private": false,
	}, nil)
	status, _ := th.req("POST",
		"/api/repos/alice/dep3/environments/no-such-env/deployments", sess,
		map[string]any{"commit_sha": "abc1234"})
	if status != http.StatusNotFound {
		t.Errorf("unknown env: %d", status)
	}
}

func TestCreateDeployment_BadJSON(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "dep4", "is_private": false,
	}, nil)
	th.reqJSON("POST", "/api/repos/alice/dep4/environments", sess, map[string]any{
		"name": "prod",
	}, nil)
	status, _ := th.req("POST",
		"/api/repos/alice/dep4/environments/prod/deployments", sess, "garbage")
	if status != http.StatusBadRequest {
		t.Errorf("bad json: %d", status)
	}
}

func TestListDeployments_OwnerEmptyShapeOK(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "dep5", "is_private": false,
	}, nil)
	status, body := th.req("GET", "/api/repos/alice/dep5/deployments", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("list: %d %s", status, body)
	}
}

func TestUpdateDeployment_UnknownIDDoesNotCrash(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "dep6", "is_private": false,
	}, nil)
	// Update is an idempotent UPDATE — no rows affected on unknown id, but
	// must not 5xx.
	status, body := th.req("PATCH", "/api/repos/alice/dep6/deployments/99999", sess, map[string]any{
		"state": "success",
	})
	if status >= 500 {
		t.Errorf("update unknown 5xx: %d %s", status, body)
	}
}

func TestApproveDeployment_RequiresApprovalGate(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "dep7", "is_private": false,
	}, nil)
	sha, err := th.h.Git.InitFirstCommit("alice", "dep7", "main", "README.md",
		"# Deployment fixture", "Alice", "alice@example.test", "")
	if err != nil {
		t.Fatal(err)
	}
	th.reqJSON("POST", "/api/repos/alice/dep7/environments", sess, map[string]any{
		"name":             "production",
		"require_approval": true,
		"branch_pattern":   "main",
	}, nil)
	var deployment struct {
		ID    int64  `json:"id"`
		State string `json:"state"`
	}
	status := th.reqJSON("POST",
		"/api/repos/alice/dep7/environments/production/deployments", sess,
		map[string]any{"commit_sha": sha, "branch": "refs/heads/main"}, &deployment)
	if status != http.StatusCreated || deployment.State != "pending" || deployment.ID <= 0 {
		t.Fatalf("protected deployment: status %d, deployment %+v", status, deployment)
	}
	id := strconv.FormatInt(deployment.ID, 10)

	status = th.reqJSON("POST", "/api/repos/alice/dep7/deployments/"+id+"/approve", sess, nil, &deployment)
	if status != http.StatusOK || deployment.State != "in_progress" {
		t.Fatalf("approve deployment: status %d, deployment %+v", status, deployment)
	}
}

func TestRejectDeployment_UnknownIDDoesNotCrash(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "dep8", "is_private": false,
	}, nil)
	status, body := th.req("POST", "/api/repos/alice/dep8/deployments/99999/reject", sess, nil)
	if status >= 500 {
		t.Errorf("reject unknown 5xx: %d %s", status, body)
	}
}

// ---------------- User PAT tokens ----------------

func TestListTokens_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/user/tokens", nil, nil)
	if status == http.StatusOK {
		t.Errorf("anon list tokens: %d", status)
	}
}

func TestListTokens_AuthedFreshUserEmpty(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("GET", "/api/user/tokens", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("list tokens: %d %s", status, body)
	}
	if !strings.HasPrefix(strings.TrimSpace(string(body)), "[") {
		t.Errorf("not array: %s", body)
	}
}

func TestCreateToken_RoundTripPlainOnceVisible(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	var out map[string]any
	status := th.reqJSON("POST", "/api/user/tokens", sess, map[string]any{
		"name":   "ci-runner",
		"scopes": []string{"repo:read", "repo:write"},
	}, &out)
	if status != http.StatusCreated {
		t.Fatalf("create token: %d %v", status, out)
	}
	if plain, _ := out["plain"].(string); plain == "" {
		t.Error("response missing plaintext token (only-shown-once)")
	}
	if t1, _ := out["token"].(map[string]any); t1 == nil {
		t.Errorf("response missing token DTO: %v", out)
	}

	// Subsequent list includes the token (without plaintext).
	_, body := th.req("GET", "/api/user/tokens", sess, nil)
	if !strings.Contains(string(body), "ci-runner") {
		t.Errorf("list missing token: %s", body)
	}
}

func TestCreateToken_BadJSON(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("POST", "/api/user/tokens", sess, "garbage")
	if status != http.StatusBadRequest {
		t.Errorf("bad json: %d", status)
	}
}

func TestDeleteToken_Roundtrip(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	var out map[string]any
	th.reqJSON("POST", "/api/user/tokens", sess, map[string]any{
		"name": "to-delete",
	}, &out)
	tokenObj, _ := out["token"].(map[string]any)
	idF, _ := tokenObj["id"].(float64)
	id := strconv.FormatInt(int64(idF), 10)

	status, _ := th.req("DELETE", "/api/user/tokens/"+id, sess, nil)
	if status != http.StatusNoContent {
		t.Errorf("delete: %d", status)
	}
	// Subsequent delete on same ID → 404.
	status, _ = th.req("DELETE", "/api/user/tokens/"+id, sess, nil)
	if status != http.StatusNotFound {
		t.Errorf("delete twice: %d", status)
	}
}

func TestDeleteToken_UnknownID(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("DELETE", "/api/user/tokens/99999", sess, nil)
	if status != http.StatusNotFound {
		t.Errorf("unknown id: %d", status)
	}
}

func TestDeleteToken_BadID(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("DELETE", "/api/user/tokens/not-a-number", sess, nil)
	if status != http.StatusBadRequest {
		t.Errorf("bad id: %d", status)
	}
}

func TestDeleteToken_CrossUserRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	var out map[string]any
	th.reqJSON("POST", "/api/user/tokens", aliceSess, map[string]any{
		"name": "alice-token",
	}, &out)
	tokenObj, _ := out["token"].(map[string]any)
	idF, _ := tokenObj["id"].(float64)
	id := strconv.FormatInt(int64(idF), 10)

	th.createUser("bob", "bobpass1234567", false)
	bobSess := th.loginAs("bob", "bobpass1234567")
	// Bob tries to delete alice's token — must NOT succeed.
	status, _ := th.req("DELETE", "/api/user/tokens/"+id, bobSess, nil)
	if status == http.StatusNoContent {
		t.Errorf("bob deleted alice's token: %d", status)
	}
}
