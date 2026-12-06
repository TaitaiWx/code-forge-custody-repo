package http

import (
	"net/http"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

func TestRepositoryNamesFollowNamespace(t *testing.T) {
	h := newTestHarnessWithDSN(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	const password = "forgedtest1234"
	creatorID := h.createUser("namespacecreator", password, false)
	otherID := h.createUser("namespacemember", password, false)
	creator := h.loginAs("namespacecreator", password)
	other := h.loginAs("namespacemember", password)
	ctx := t.Context()
	const first, second = "namespacealpha", "namespacebeta"
	for _, name := range []string{first, second} {
		org, err := h.store.CreateOrg(ctx, name, "", creatorID)
		if err != nil {
			t.Fatal(err)
		}
		if err := h.store.AddOrgMember(ctx, org.ID, otherID, store.OrgRoleMember); err != nil {
			t.Fatal(err)
		}
	}
	ids := map[int64]bool{}
	for _, name := range []string{first, second, "namespacecreator"} {
		var repo struct {
			ID    int64  `json:"id"`
			Owner string `json:"owner"`
		}
		code := h.reqJSON(http.MethodPost, "/api/repos", creator, map[string]any{"owner": name, "name": "same-name"}, &repo)
		if code != 201 || repo.ID <= 0 || ids[repo.ID] || repo.Owner != name {
			t.Errorf("create in %s = %d %+v", name, code, repo)
		}
		ids[repo.ID] = true
	}
	if status, body := h.req(http.MethodPost, "/api/repos", other, map[string]any{"owner": first, "name": "same-name"}); status != 409 {
		t.Errorf("another creator in the same namespace = %d %s, want conflict", status, body)
	}
	if status, body := h.req(http.MethodPost, "/api/repos", creator, map[string]any{"owner": first, "name": "SAME-NAME"}); status != 409 {
		t.Errorf("case-insensitive namespace uniqueness = %d %s, want conflict", status, body)
	}
}

func TestDeletingAccountPreservesOrganizationHistory(t *testing.T) {
	h := newTestHarnessWithDSN(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	const password = "forgedtest1234"
	leadID := h.createUser("historylead", password, true)
	creatorID := h.createUser("historycreator", password, false)
	lead, creator := h.loginAs("historylead", password), h.loginAs("historycreator", password)
	ctx := t.Context()
	org, err := h.store.CreateOrg(ctx, "historyorg", "", leadID)
	if err != nil {
		t.Fatal(err)
	}
	if err := h.store.AddOrgMember(ctx, org.ID, creatorID, store.OrgRoleMember); err != nil {
		t.Fatal(err)
	}
	const path = "/api/repos/historyorg/shared"
	for _, item := range []map[string]any{{"owner": org.Name, "name": "shared", "is_private": true}, {"name": "personal"}} {
		if status, body := h.req(http.MethodPost, "/api/repos", creator, item); status != 201 {
			t.Fatalf("repo create = %d %s", status, body)
		}
	}
	project, err := h.store.GetRepo(ctx, org.Name, "shared")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := h.store.CreateIssue(ctx, project.ID, creatorID, "Team decision", "Keep it"); err != nil {
		t.Fatal(err)
	}
	pr, err := h.store.CreatePR(ctx, project.ID, creatorID, "Team change", "", "feature", "main")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := h.store.AddPRComment(ctx, pr.ID, creatorID, "Keep this review"); err != nil {
		t.Fatal(err)
	}
	if status, body := h.req(http.MethodPost, "/api/account/delete", creator, map[string]string{"current": password}); status != 204 {
		t.Errorf("delete account = %d %s", status, body)
	}
	if status, body := h.req(http.MethodGet, "/api/auth/me", creator, nil); status != 401 {
		t.Errorf("deleted account session = %d %s", status, body)
	}
	if status, body := h.req(http.MethodGet, "/api/repos/historycreator/personal", lead, nil); status != 404 {
		t.Errorf("personal repo must be in trash, got %d %s", status, body)
	}
	if _, err := h.store.PurgeTrash(ctx, time.Now().AddDate(0, 0, 35)); err != nil {
		t.Errorf("purge trash: %v", err)
	}
	for route, text := range map[string]string{path: "shared", path + "/issues/1": "Team decision", path + "/prs/1/comments": "Keep this review"} {
		if status, body := h.req(http.MethodGet, route, lead, nil); status != 200 || !strings.Contains(string(body), text) {
			t.Errorf("organization history %s = %d %s", route, status, body)
		}
	}
	if err := h.store.RestoreUser(ctx, creatorID); err == nil {
		t.Error("a permanently closed account was restored")
	}
	if status, body := h.req(http.MethodGet, "/api/admin/users", lead, nil); status != 200 || strings.Contains(string(body), "historycreator") {
		t.Errorf("closed account remained in the active user listing = %d %s", status, body)
	}
}

func TestDeletingLastSiteAdministratorViaHTTP(t *testing.T) {
	h := newTestHarness(t)
	const password = "forgedtest1234"
	h.createUser("lastadmin", password, true)
	admin := h.loginAs("lastadmin", password)
	if status, body := h.req(http.MethodDelete, "/api/admin/users/lastadmin", admin, nil); status != 409 {
		t.Errorf("last active administrator delete = %d %s", status, body)
	}
	if status, body := h.req(http.MethodPost, "/api/account/delete", admin, map[string]string{"current": password}); status != 409 {
		t.Errorf("last active administrator self-delete = %d %s", status, body)
	}
}
