package http

import (
	"encoding/csv"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/store/storetest"
)

func TestOrgRepositoryAccessFollowsCurrentMembership(t *testing.T) {
	ctx := t.Context()
	h := newTestHarnessWithDSN(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	const password = "forgedtest1234"
	leadID := h.createUser("teamlead", password, false)
	contributorID := h.createUser("contributor", password, false)
	lead, contributor := h.loginAs("teamlead", password), h.loginAs("contributor", password)
	org, err := h.store.CreateOrg(ctx, "workspace", "", leadID)
	if err != nil {
		t.Fatal(err)
	}
	if err := h.store.AddOrgMember(ctx, org.ID, contributorID, store.OrgRoleMember); err != nil {
		t.Fatal(err)
	}
	const name = "workspace-vault"
	const repoPath = "/api/repos/workspace/" + name
	const gitRead = "/workspace/" + name + ".git/info/refs?service=git-upload-pack"
	const gitWrite = "/workspace/" + name + ".git/info/refs?service=git-receive-pack"
	if status, body := h.req(http.MethodPost, "/api/repos", contributor, map[string]any{
		"owner": org.Name, "name": name, "is_private": true,
	}); status != 201 {
		t.Fatalf("create organization repo = %d %s", status, body)
	}
	project, err := h.store.GetRepo(ctx, org.Name, name)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := h.h.Git.InitFirstCommit(org.Name, name, "main", "catalog-info.yaml", catalogFixture, "Forge Test", "forge@example.test", "Publish descriptor"); err != nil {
		t.Fatal(err)
	}
	if err := h.store.IndexFile(ctx, project.ID, "main", "sample.txt", "workspacecapacityfixture"); err != nil {
		t.Fatal(err)
	}
	if err := h.store.SetServiceCatalogRegistration(ctx, project.ID, true); err != nil {
		t.Fatal(err)
	}
	if h.store.CanAdminRepoCtx(ctx, project, contributorID, false) {
		t.Error("creating an organization repository should not elevate a member to administrator")
	}
	if status, body := h.req(http.MethodGet, repoPath, contributor, nil); status != 200 {
		t.Fatalf("active member read = %d %s", status, body)
	}
	if status, body := h.req(http.MethodGet, gitWrite, contributor, nil); status != 200 {
		t.Fatalf("active member Git write advertisement = %d %s", status, body)
	}
	const codeSearch = "/api/search?q=workspacecapacityfixture"
	const entitySearch = "/api/search/entities?q=" + name
	if status, body := h.req(http.MethodGet, codeSearch, lead, nil); status != 200 || !strings.Contains(string(body), `"owner":"workspace"`) {
		t.Errorf("organization owner should find the code under the organization URL, got %d %s", status, body)
	}
	if status, body := h.req(http.MethodGet, entitySearch, lead, nil); status != 200 || !strings.Contains(string(body), name) {
		t.Errorf("organization owner's entity search = %d %s", status, body)
	}
	if status, body := h.req(http.MethodDelete, "/api/orgs/workspace/members/contributor", lead, nil); status != 204 {
		t.Fatalf("remove member = %d %s", status, body)
	}
	for _, route := range []string{"/api/repos", "/api/catalog", codeSearch, entitySearch, "/api/users/contributor"} {
		if status, body := h.req(http.MethodGet, route, contributor, nil); status != 200 || strings.Contains(string(body), name) {
			t.Errorf("former member's %s = %d %s", route, status, body)
		}
	}
	for _, method := range []string{http.MethodGet, http.MethodPatch} {
		if status, body := h.req(method, repoPath, contributor, nil); status != 403 {
			t.Errorf("former member's %s = %d %s", method, status, body)
		}
	}
	for _, route := range []string{gitRead, gitWrite} {
		if status, body := h.req(http.MethodGet, route, contributor, nil); status != 403 {
			t.Errorf("former member's Git advertisement = %d %s", status, body)
		}
	}
	if status, body := h.req(http.MethodGet, entitySearch, nil, nil); status != 200 || strings.Contains(string(body), name) {
		t.Errorf("anonymous entity search = %d %s", status, body)
	}
	if status, body := h.req(http.MethodPost, repoPath+"/collaborators", lead, map[string]string{"username": "contributor", "perm": "read"}); status != 201 {
		t.Fatalf("grant explicit collaborator access = %d %s", status, body)
	}
	if status, body := h.req(http.MethodGet, repoPath, contributor, nil); status != 200 {
		t.Errorf("explicit reader = %d %s", status, body)
	}
	if status, body := h.req(http.MethodGet, gitRead, contributor, nil); status != 200 {
		t.Errorf("explicit reader's Git read advertisement = %d %s", status, body)
	}
	if status, body := h.req(http.MethodGet, codeSearch, contributor, nil); status != 200 || !strings.Contains(string(body), name) {
		t.Errorf("explicit reader's code search = %d %s", status, body)
	}
	if status, body := h.req(http.MethodPatch, repoPath, contributor, nil); status != 403 {
		t.Errorf("explicit reader's write = %d %s", status, body)
	}
}

func TestOrgMemberChangesAreAudited(t *testing.T) {
	dsn := storetest.PostgresSchema(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	h := newTestHarnessWithDSN(t, dsn)
	ctx := t.Context()
	const password = "test-password-long"
	ownerID := h.createUser("audit-owner", password, false)
	memberID := h.createUser("audit-member", password, false)
	h.createUser("site-admin", password, true)
	owner, member := h.loginAs("audit-owner", password), h.loginAs("audit-member", password)
	admin := h.loginAs("site-admin", password)
	org, err := h.store.CreateOrg(ctx, "audit-team", "", ownerID)
	if err != nil {
		t.Fatal(err)
	}
	const members = "/api/orgs/audit-team/members"
	if status, _ := h.req(http.MethodPost, members, member, map[string]string{"username": "audit-member", "role": "admin"}); status != http.StatusForbidden {
		t.Fatalf("unauthorized membership edit = %d", status)
	}
	for _, role := range []string{"", store.OrgRoleAdmin, store.OrgRoleAdmin} {
		if status, body := h.req(http.MethodPost, members, owner, map[string]string{"username": "audit-member", "role": role}); status != http.StatusNoContent {
			t.Fatalf("set org member to %q = %d %s", role, status, body)
		}
	}
	if err := h.store.SoftDeleteUser(ctx, memberID); err != nil {
		t.Fatal(err)
	}
	if status, body := h.req(http.MethodDelete, members+"/audit-member", owner, nil); status != http.StatusNoContent {
		t.Fatalf("remove org member = %d %s", status, body)
	}
	auditURL := fmt.Sprintf("/api/admin/audit?target_type=org&target_id=%d", org.ID)
	var events []store.AuditEvent
	if status := h.reqJSON(http.MethodGet, auditURL, admin, nil, &events); status != http.StatusOK || len(events) != 3 {
		t.Fatalf("membership audit events = %d %+v", status, events)
	}
	want := []struct{ action, from, to string }{
		{"org.member.remove", store.OrgRoleAdmin, ""},
		{"org.member.update", store.OrgRoleMember, store.OrgRoleAdmin},
		{"org.member.add", "", store.OrgRoleMember},
	}
	for i, event := range events {
		var detail struct {
			UserID       int64  `json:"user_id"`
			Username     string `json:"username"`
			PreviousRole string `json:"previous_role"`
			Role         string `json:"role"`
		}
		if err := json.Unmarshal([]byte(event.Detail), &detail); err != nil {
			t.Fatal(err)
		}
		if event.ActorID != ownerID || event.ActorName != "audit-owner" || event.TargetID != org.ID || event.TargetName != org.Name ||
			event.Action != want[i].action || detail.UserID != memberID || detail.Username != "audit-member" ||
			detail.PreviousRole != want[i].from || detail.Role != want[i].to {
			t.Fatalf("membership event %d = %+v, want %+v", i, event, want[i])
		}
	}
	if status, _ := h.req(http.MethodGet, auditURL+"&format=csv", owner, nil); status != http.StatusForbidden {
		t.Fatalf("organization owner without site admin accessed audit CSV = %d", status)
	}
	status, body := h.req(http.MethodGet, auditURL+"&action=org.member.remove&format=csv", admin, nil)
	rows, err := csv.NewReader(strings.NewReader(string(body))).ReadAll()
	if status != http.StatusOK || err != nil || len(rows) != 2 || len(rows[0]) != 11 || len(rows[1]) != 11 || rows[0][4] != "action" ||
		rows[1][3] != "audit-owner" || rows[1][4] != "org.member.remove" || !strings.Contains(rows[1][10], `"username":"audit-member"`) {
		t.Fatalf("filtered audit CSV = %d %q (%v)", status, body, err)
	}
	for _, filter := range []string{"actor_id=bad", "target_id=-1", "since=bad", "limit=501", "until=bad", "target_id=1&target_id=2"} {
		if status, _ := h.req(http.MethodGet, "/api/admin/audit?format=csv&"+filter, admin, nil); status != http.StatusBadRequest {
			t.Fatalf("malformed CSV filter %q = %d", filter, status)
		}
	}
	if err := h.store.AddOrgMember(ctx, org.ID, ownerID, store.OrgRoleMember); err != nil {
		t.Fatal(err)
	}
	_, err = h.store.SetOrgMemberWithAudit(ctx, memberID, store.OrgRoleAdmin, store.AuditEvent{
		ActorID: ownerID, TargetID: org.ID, TargetType: "org", TargetName: org.Name,
	})
	if !errors.Is(err, store.ErrOrgMemberPermission) {
		t.Fatalf("stale organization owner could grant membership: %v", err)
	}
}

func TestAuditTimeWindowAndRetention(t *testing.T) {
	dsn := storetest.PostgresSchema(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	h := newTestHarnessWithDSN(t, dsn)
	ctx := t.Context()
	cutoff := time.Date(2026, 1, 2, 0, 0, 0, 0, time.UTC)
	for action, ts := range map[string]time.Time{
		"before": cutoff.Add(-time.Nanosecond), "exact": cutoff, "after": cutoff.Add(123 * time.Millisecond),
	} {
		if _, err := h.store.DB().ExecContext(ctx, `INSERT INTO audit_events (ts, action) VALUES (?, ?)`, ts.Format(time.RFC3339Nano), action); err != nil {
			t.Fatal(err)
		}
	}
	from, err := h.store.ListAuditEvents(ctx, store.AuditFilter{Since: cutoff})
	if err != nil || len(from) != 2 {
		t.Fatalf("inclusive lower bound = %+v %v", from, err)
	}
	before, err := h.store.ListAuditEvents(ctx, store.AuditFilter{Until: cutoff})
	if err != nil || len(before) != 1 || before[0].Action != "before" {
		t.Fatalf("exclusive upper bound = %+v %v", before, err)
	}
	if count, err := h.store.PruneAudit(ctx, cutoff); err != nil || count != 1 {
		t.Fatalf("bounded audit pruning = %d %v", count, err)
	}
}

func TestOrgMemberChangesRollBackWhenAuditFails(t *testing.T) {
	dsn := storetest.PostgresSchema(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	h := newTestHarnessWithDSN(t, dsn)
	ctx := t.Context()
	const password = "test-password-long"
	ownerID := h.createUser("rollback-owner", password, false)
	memberID := h.createUser("rollback-member", password, false)
	newID := h.createUser("rollback-new", password, false)
	owner := h.loginAs("rollback-owner", password)
	org, err := h.store.CreateOrg(ctx, "rollback-team", "", ownerID)
	if err != nil {
		t.Fatal(err)
	}
	if err := h.store.AddOrgMember(ctx, org.ID, memberID, store.OrgRoleMember); err != nil {
		t.Fatal(err)
	}
	if _, err := h.store.DB().ExecContext(ctx, `ALTER TABLE audit_events RENAME TO audit_events_fixture`); err != nil {
		t.Fatal(err)
	}
	const members = "/api/orgs/rollback-team/members"
	for _, username := range []string{"rollback-new", "rollback-member"} {
		if status, body := h.req(http.MethodPost, members, owner, map[string]string{"username": username, "role": "admin"}); status != http.StatusServiceUnavailable {
			t.Fatalf("set %s without audit table = %d %s", username, status, body)
		}
	}
	if status, body := h.req(http.MethodDelete, members+"/rollback-member", owner, nil); status != http.StatusServiceUnavailable {
		t.Fatalf("remove member without audit table = %d %s", status, body)
	}
	if got := h.store.OrgRoleOf(ctx, org.ID, newID); got != "" {
		t.Fatalf("failed grant left membership %q", got)
	}
	if got := h.store.OrgRoleOf(ctx, org.ID, memberID); got != store.OrgRoleMember {
		t.Fatalf("failed update or removal changed the original role to %q", got)
	}
}
