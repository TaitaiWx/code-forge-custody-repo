package http

import (
	"net/http"
	"strings"
	"testing"
)

const catalogFixture = `apiVersion: backstage.io/v1alpha1
kind: Component
metadata:
  name: orders
  title: Order Service
spec:
  type: service
  lifecycle: production
  owner: group:default/commerce
`

func TestCatalogUsesDefaultBranchAndRepositoryPermissions(t *testing.T) {
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("bob", "bobpass1234", false)
	alice := th.loginAs("alice", "alicepass1234")
	bob := th.loginAs("bob", "bobpass1234")
	if status, body := th.req("POST", "/api/repos", alice, map[string]any{"name": "orders", "is_private": true}); status != http.StatusCreated {
		t.Fatalf("create repo: %d %s", status, body)
	}
	const repoPath = "/api/repos/alice/orders/catalog"
	if status, body := th.req("PUT", repoPath, alice, nil); status != http.StatusUnprocessableEntity {
		t.Fatalf("registration without descriptor: %d %s", status, body)
	}
	sha, err := th.h.Git.InitFirstCommit("alice", "orders", "main", "catalog-info.yaml", catalogFixture, "Alice", "alice@example.test", "Catalog descriptor")
	if err != nil {
		t.Fatal(err)
	}
	if status, body := th.req("PUT", repoPath, alice, nil); status != http.StatusOK || !strings.Contains(string(body), sha) {
		t.Fatalf("register default branch descriptor: %d %s", status, body)
	}
	if status, _ := th.req("GET", "/api/catalog", nil, nil); status != http.StatusUnauthorized {
		t.Fatalf("anonymous catalog = %d", status)
	}
	if status, body := th.req("GET", "/api/catalog", bob, nil); status != http.StatusOK || strings.Contains(string(body), "orders") {
		t.Fatalf("catalog leaked a private service: %d %s", status, body)
	}
	repo, err := th.store.GetRepo(t.Context(), "alice", "orders")
	if err != nil {
		t.Fatal(err)
	}
	bobUser, err := th.store.GetUserByUsername(t.Context(), "bob")
	if err != nil {
		t.Fatal(err)
	}
	if err := th.store.AddCollaborator(t.Context(), repo.ID, bobUser.ID, "write"); err != nil {
		t.Fatal(err)
	}
	if status, body := th.req("GET", "/api/catalog", bob, nil); status != http.StatusOK || !strings.Contains(string(body), "group:default/commerce") {
		t.Fatalf("collaborator catalog: %d %s", status, body)
	}
	if status, body := th.req("DELETE", repoPath, bob, nil); status != http.StatusForbidden {
		t.Fatalf("writer changed catalog registration: %d %s", status, body)
	}
	updated := strings.Replace(catalogFixture, "group:default/commerce", "group:default/orders", 1)
	sha, err = th.h.Git.FileEdit("alice", "orders", "main", "catalog-info.yaml", updated, "Alice", "alice@example.test", "Transfer service responsibility")
	if err != nil {
		t.Fatal(err)
	}
	if status, body := th.req("GET", repoPath, bob, nil); status != http.StatusOK || !strings.Contains(string(body), sha) || !strings.Contains(string(body), "group:default/orders") {
		t.Fatalf("catalog did not reflect the new commit: %d %s", status, body)
	}
	if _, err := th.store.CreateProtection(t.Context(), repo.ID, "main", true, false, false); err != nil {
		t.Fatal(err)
	}
	for _, method := range []string{"PUT", "DELETE"} {
		status, body := th.req(method, "/api/repos/alice/orders/files", alice, map[string]any{"path": "catalog-info.yaml", "content": catalogFixture})
		if status != http.StatusForbidden {
			t.Fatalf("protected branch via %s: %d %s", method, status, body)
		}
	}
	if _, err := th.h.Git.FileEdit("alice", "orders", "main", "catalog-info.yaml", strings.Repeat("x", 32769), "Alice", "alice@example.test", "Oversized descriptor"); err != nil {
		t.Fatal(err)
	}
	if status, body := th.req("GET", repoPath, bob, nil); status != http.StatusOK || !strings.Contains(string(body), `"issue":"invalid"`) || strings.Contains(string(body), "group:default/orders") {
		t.Fatalf("stale or invalid descriptor data: %d %s", status, body)
	}
	if err := th.store.SoftDeleteRepo(t.Context(), repo.ID); err != nil {
		t.Fatal(err)
	}
	if status, body := th.req("GET", "/api/catalog", alice, nil); status != http.StatusOK || strings.Contains(string(body), "orders") {
		t.Fatalf("catalog leaked a trashed repository: %d %s", status, body)
	}
}

func TestCatalogTemplateCreatesOneCommitAndRespectsBranchProtection(t *testing.T) {
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	alice := th.loginAs("alice", "alicepass1234")
	const namespace, name = "alice", "template-service"
	if status, body := th.req("POST", "/api/repos", alice, map[string]any{"name": name}); status != http.StatusCreated {
		t.Fatalf("create repo: %d %s", status, body)
	}
	repo, err := th.store.GetRepo(t.Context(), namespace, name)
	if err != nil {
		t.Fatal(err)
	}
	protection, err := th.store.CreateProtection(t.Context(), repo.ID, "main", true, false, false)
	if err != nil {
		t.Fatal(err)
	}
	const route = "/api/repos/alice/template-service/catalog/bootstrap"
	payload := map[string]any{"owner": "group:default/commerce"}
	if status, body := th.req("POST", route, alice, payload); status != http.StatusForbidden {
		t.Fatalf("template bypassed branch protection: %d %s", status, body)
	}
	if err := th.store.DeleteProtection(t.Context(), repo.ID, protection); err != nil {
		t.Fatal(err)
	}
	if status, body := th.req("POST", route, alice, payload); status != http.StatusCreated {
		t.Fatalf("initialize service template: %d %s", status, body)
	}
	commits, err := th.h.Git.Commits(namespace, name, "main", 5)
	if err != nil || len(commits) != 1 {
		t.Fatalf("initial commits = %d, err = %v", len(commits), err)
	}
	for _, path := range []string{"README.md", "catalog-info.yaml", ".forge/workflow.yaml"} {
		if contents, err := th.h.Git.Blob(namespace, name, "main", path); err != nil || len(contents) == 0 {
			t.Fatalf("template file %s: %v", path, err)
		}
	}
	if status, body := th.req("POST", route, alice, payload); status != http.StatusConflict {
		t.Fatalf("template accepted a second initialization: %d %s", status, body)
	}
}
