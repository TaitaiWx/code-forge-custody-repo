package http

import (
	"encoding/json"
	"net/http"
	"net/url"
	"os"
	"strconv"
	"strings"
	"testing"

	"github.com/fengwenxuan/forged/internal/store"
)

func TestGroupSecretProtectionInheritsAtWriteTime(t *testing.T) {
	h := newTestHarnessWithDSN(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	h.h.InternalToken = "secret-policy-test-token"
	const password = "fixture-password"
	ownerID := h.createUser("policy-owner", password, false)
	childID := h.createUser("policy-child", password, false)
	memberID := h.createUser("policy-member", password, false)
	owner := h.loginAs("policy-owner", password)
	child := h.loginAs("policy-child", password)
	member := h.loginAs("policy-member", password)
	ctx := t.Context()
	group, err := h.store.CreateOrg(ctx, "policy-group", "", ownerID)
	if err != nil {
		t.Fatal(err)
	}
	subgroup, err := h.store.CreateSubgroup(ctx, group.ID, "child", "", childID)
	if err != nil {
		t.Fatal(err)
	}
	if err := h.store.AddOrgMember(ctx, group.ID, memberID, store.OrgRoleMember); err != nil {
		t.Fatal(err)
	}
	request := func(method, path string, actor *session, data any, want int) string {
		t.Helper()
		status, body := h.req(method, path, actor, data)
		if status != want {
			t.Fatalf("%s %s = %d (%s), want %d", method, path, status, body, want)
		}
		return string(body)
	}
	mode := func(body, key, want string) {
		t.Helper()
		var data map[string]json.RawMessage
		if err := json.Unmarshal([]byte(body), &data); err != nil || string(data[key]) != strconv.Quote(want) {
			t.Fatalf("expected %s = %s, got %s", key, want, body)
		}
	}
	policy := "/api/groups/secret-protection?path=" + url.QueryEscape(group.Name)
	childPolicy := "/api/groups/secret-protection?path=" + url.QueryEscape(subgroup.Name)
	repo := "/api/repos/" + url.PathEscape(subgroup.Name) + "/example"
	config := func(value string) map[string]string { return map[string]string{"mode": value} }

	request("POST", "/api/repos", child, map[string]any{"owner": subgroup.Name, "name": "example", "is_private": true}, 201)
	request("POST", "/api/repos", owner, map[string]any{"name": "personal", "is_private": true}, 201)
	request("PUT", policy, member, config("block"), 403)
	request("GET", policy, child, nil, 403)
	request("PUT", policy, owner, config("invalid"), 400)
	request("PUT", policy, owner, config("block"), 200)
	mode(request("PUT", childPolicy, child, config("disabled"), 200), "effective_mode", "block")
	mode(request("GET", childPolicy, member, nil, 200), "inherited_minimum", "block")
	before := request("PUT", repo+"/secret-protection", child, config("monitor"), 200)
	mode(before, "mode", "monitor")
	mode(before, "effective_mode", "block")
	mode(before, "inherited_minimum", "block")
	mode(request("GET", "/api/repos/policy-owner/personal/secret-protection", owner, nil, 200), "effective_mode", "disabled")

	project, err := h.store.GetRepo(ctx, subgroup.Name, "example")
	if err != nil {
		t.Fatal(err)
	}
	push := func(scan string, want int) {
		t.Helper()
		payload := "repo_id=" + strconv.FormatInt(project.ID, 10) + "\nold=" + strings.Repeat("0", 40) +
			"\nnew=" + strings.Repeat("a", 40) + "\nref=refs/heads/main\npusher=policy-child\n"
		req, err := http.NewRequest(http.MethodPost, h.srv.URL+"/internal/check-push", strings.NewReader(payload))
		if err != nil {
			t.Fatal(err)
		}
		req.Header.Set("Content-Type", "text/plain")
		req.Header.Set("X-Forged-Internal-Token", h.h.InternalToken)
		req.Header.Set("X-Forged-Scan-Push", scan)
		req.Header.Set("X-Forged-Check-Storage", "skip")
		resp, err := h.srv.Client().Do(req)
		if err != nil {
			t.Fatal(err)
		}
		defer resp.Body.Close()
		if resp.StatusCode != want {
			t.Fatalf("check-push with scan %q = %d, want %d", scan, resp.StatusCode, want)
		}
	}
	push("0", 409)
	push("1", 200)
	value := "-----BEGIN OPENSSH " + "PRIVATE KEY-----\n" + strings.Repeat("X", 48) + "\n"
	request("POST", repo+"/init", child, map[string]string{"content": value}, 422)
	request("PUT", policy, owner, config("disabled"), 200)
	mode(request("GET", repo+"/secret-protection", child, nil, 200), "effective_mode", "monitor")
	request("POST", repo+"/init", child, map[string]string{"content": value}, 201)
}

func TestSecretProtectionRedactsAndBlocksWebWrites(t *testing.T) {
	h := newTestHarnessWithDSN(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	const owner, name = "scan-owner", "scanner"
	const password = "scanner-password"
	const marker = "-----BEGIN OPENSSH " + "PRIVATE KEY-----"
	value := marker + "\n" + strings.Repeat("X", 48) + "\n"
	const api = "/api/repos/" + owner + "/" + name
	h.createUser(owner, password, false)
	h.createUser("scan-writer", password, false)
	ownerSession := h.loginAs(owner, password)
	writer := h.loginAs("scan-writer", password)
	request := func(method, path string, actor *session, data any, wanted int) string {
		t.Helper()
		status, body := h.req(method, path, actor, data)
		if status != wanted {
			t.Fatalf("%s %s = %d (%s), want %d", method, path, status, body, wanted)
		}
		return string(body)
	}
	request(http.MethodPost, "/api/repos", ownerSession, map[string]any{"name": name, "is_private": true}, 201)
	repo, err := h.store.GetRepo(t.Context(), owner, name)
	if err != nil {
		t.Fatal(err)
	}
	user, err := h.store.GetUserByUsername(t.Context(), "scan-writer")
	if err != nil {
		t.Fatal(err)
	}
	if err := h.store.AddCollaborator(t.Context(), repo.ID, user.ID, "write"); err != nil {
		t.Fatal(err)
	}
	config := func(mode string, status int) {
		t.Helper()
		request(http.MethodPut, api+"/secret-protection", ownerSession, map[string]string{"mode": mode}, status)
	}
	config("invalid", 400)
	config("block", 200)
	request(http.MethodPut, api+"/secret-protection", writer, map[string]string{"mode": "disabled"}, 403)
	request(http.MethodGet, api+"/secret-protection", writer, nil, 403)
	if empty := request(http.MethodPost, api+"/secret-protection/scan", ownerSession, nil, 200); !strings.Contains(empty, `"complete":true`) {
		t.Fatalf("empty history scan did not complete: %s", empty)
	}
	if got := request(http.MethodPost, api+"/init", ownerSession, map[string]string{"content": value}, 422); strings.Contains(got, marker) {
		t.Fatal("initialization response exposed a matching secret")
	}
	if _, err := h.h.Git.BranchCommit(owner, name, "main"); err == nil {
		t.Fatal("rejected initialization created a branch")
	}
	request(http.MethodPost, api+"/init", ownerSession, map[string]string{"content": "clean\n"}, 201)
	files := map[string]string{"path": "sample.txt", "content": value, "message": "add sample"}
	if got := request(http.MethodPut, api+"/files", writer, files, 422); strings.Contains(got, marker) {
		t.Fatal("web edit response exposed a matching secret")
	}
	if _, err := h.h.Git.Blob(owner, name, "main", "sample.txt"); err == nil {
		t.Fatal("rejected edit changed the target branch")
	}
	config("monitor", 200)
	request(http.MethodPut, api+"/files", writer, files, 200)
	config("block", 200)
	files["content"] = "ordinary change\n"
	files["path"] = "ordinary.txt"
	request(http.MethodPut, api+"/files", writer, files, 200)
	history := request(http.MethodPost, api+"/secret-protection/scan", ownerSession, nil, 200)
	var result struct {
		Complete bool `json:"complete"`
		Findings []struct {
			Rule string `json:"rule"`
		} `json:"findings"`
	}
	if err := json.Unmarshal([]byte(history), &result); err != nil || !result.Complete ||
		len(result.Findings) != 1 || result.Findings[0].Rule != "private-key" || strings.Contains(history, marker) {
		t.Fatalf("unexpected historical scan: %s (%v)", history, err)
	}
	report := request(http.MethodGet, api+"/secret-protection", ownerSession, nil, 200)
	if !strings.Contains(report, "private-key") || !strings.Contains(report, "blocked") ||
		!strings.Contains(report, "reported") || strings.Contains(report, marker) || strings.Contains(report, strings.Repeat("X", 48)) {
		t.Fatalf("unexpected audit view: %s", report)
	}
	request(http.MethodPost, api+"/fork", writer, map[string]string{"name": "scan-fork"}, 201)
	const fork = "/api/repos/scan-writer/scan-fork"
	request(http.MethodPut, fork+"/files", writer, map[string]string{
		"path": "fork-fixture.txt", "content": marker + "\n" + strings.Repeat("Y", 48) + "\n", "message": "synthetic test",
	}, 200)
	request(http.MethodPost, api+"/cross-fork-prs", writer, map[string]string{
		"title": "Fork fixture", "source_owner": "scan-writer", "source_name": "scan-fork", "source_branch": "main",
	}, 422)
}
