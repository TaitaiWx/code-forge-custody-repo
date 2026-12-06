package http

import (
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"strings"
	"testing"
)

func TestTagProtectionAppliesToGitAndReleaseAPIs(t *testing.T) {
	h := newTestHarnessWithDSN(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	h.h.InternalToken = "test-tag-authorization"
	ctx := t.Context()
	const password = "forgedtest1234"
	h.createUser("tag-owner", password, false)
	writerID := h.createUser("tag-writer", password, false)
	owner := h.loginAs("tag-owner", password)
	writer := h.loginAs("tag-writer", password)
	if status, body := h.req(http.MethodPost, "/api/repos", owner, map[string]any{"name": "tagged", "is_private": true}); status != 201 {
		t.Fatalf("repository = %d %s", status, body)
	}
	repo, err := h.store.GetRepo(ctx, "tag-owner", "tagged")
	if err != nil {
		t.Fatal(err)
	}
	if err := h.store.AddCollaborator(ctx, repo.ID, writerID, "write"); err != nil {
		t.Fatal(err)
	}
	sha, err := h.h.Git.InitFirstCommit("tag-owner", "tagged", "main", "README.md", "release\n", "Fixture", "git@example.test", "initial")
	if err != nil {
		t.Fatal(err)
	}
	const api = "/api/repos/tag-owner/tagged"
	const rules = api + "/tag-protections"
	request := func(method, path string, sess *session, payload any, want int) []byte {
		t.Helper()
		status, body := h.req(method, path, sess, payload)
		if status != want {
			t.Errorf("%s %s = %d %s, want %d", method, path, status, body, want)
		}
		return body
	}
	rule := map[string]string{"pattern": "release*", "allowed_to_create": "administrators"}
	request("POST", rules, writer, rule, 403)
	request("POST", rules, owner, map[string]string{"pattern": "bad..tag", "allowed_to_create": "administrators"}, 400)
	request("POST", rules, owner, rule, 201)
	request("POST", rules, owner, map[string]string{"pattern": "release/hotfix-*", "allowed_to_create": "writers"}, 201)
	request("POST", rules, owner, map[string]string{"pattern": "frozen-*", "allowed_to_create": "nobody"}, 201)
	request("GET", rules, owner, nil, 200)

	check := func(pusher, tag, before, after string, expected int) {
		t.Helper()
		body := fmt.Sprintf("repo_id=%d\nold=%s\nnew=%s\nref=refs/tags/%s\npusher=%s\n", repo.ID, before, after, tag, pusher)
		req := httptest.NewRequest(http.MethodPost, "/internal/check-push", strings.NewReader(body))
		req.Header.Set("X-Forged-Internal-Token", "test-tag-authorization")
		req.Header.Set("Content-Type", "text/plain")
		w := httptest.NewRecorder()
		h.h.ServeHTTP(w, req)
		if w.Code != expected {
			t.Errorf("Git policy for %q %s = %d %s, want %d", pusher, tag, w.Code, w.Body, expected)
		}
	}
	zero := strings.Repeat("0", 40)
	other := strings.Repeat("a", 40)
	const release = "release/hotfix-v1"
	check("tag-writer", release, zero, sha, 403)
	check("tag-owner", release, zero, sha, 200)
	check("tag-owner", release, sha, other, 403)
	check("tag-owner", release, sha, zero, 403)
	check("tag-owner", "frozen-v1", zero, sha, 403)
	check("tag-writer", "preview-v1", zero, sha, 200)
	check("", release, zero, sha, 403)

	tag := map[string]string{"name": release, "target": "refs/heads/main"}
	request("POST", api+"/tags", writer, tag, 403)
	request("POST", api+"/tags", owner, tag, 201)
	request("POST", api+"/tags", owner, tag, 409)
	rel := map[string]string{"tag": release, "name": "Hotfix"}
	request("POST", api+"/releases", writer, rel, 403)
	request("POST", api+"/releases", owner, rel, 201)
	releaseURL := api + "/releases/" + url.PathEscape(release)
	request("GET", releaseURL, writer, nil, 200)
	request("PATCH", releaseURL, writer, map[string]string{"name": "Changed"}, 403)
	request("PATCH", releaseURL, owner, map[string]string{"name": "Hotfix notes"}, 200)
	pipeline, err := h.store.CreatePipeline(ctx, repo.ID, sha, "refs/tags/"+release, "release.yaml", "push")
	if err != nil {
		t.Fatal(err)
	}
	pipelineURL := fmt.Sprintf("%s/pipelines/%d", api, pipeline.ID)
	request("POST", pipelineURL+"/retry", writer, nil, 403)
	request("POST", pipelineURL+"/cancel", writer, nil, 403)
	job, err := h.store.CreateJob(ctx, pipeline.ID, "deploy", "alpine")
	if err != nil {
		t.Fatal(err)
	}
	request("POST", fmt.Sprintf("%s/jobs/%d/trigger", pipelineURL, job), writer, nil, 403)

	type listed struct {
		Name      string `json:"name"`
		ObjectID  string `json:"object_id"`
		Protected bool   `json:"protected"`
		CanDelete bool   `json:"can_delete"`
	}
	for _, view := range []struct {
		sess      *session
		canDelete bool
	}{{owner, true}, {writer, false}} {
		var tags []listed
		raw := request("GET", api+"/tags", view.sess, nil, 200)
		if err := json.Unmarshal(raw, &tags); err != nil || len(tags) != 1 || tags[0].Name != release ||
			tags[0].ObjectID != sha || !tags[0].Protected || tags[0].CanDelete != view.canDelete {
			t.Errorf("tag list = %s (%v)", raw, err)
		}
	}
	deleteURL := api + "/tags?name=" + url.QueryEscape(release) + "&object_id="
	request("DELETE", deleteURL+sha, writer, nil, 403)
	request("DELETE", deleteURL+other, owner, nil, 409)
	request("DELETE", deleteURL+sha, owner, nil, 204)
	check("tag-writer", release, zero, sha, 403)
}
