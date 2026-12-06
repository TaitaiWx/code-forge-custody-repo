package http

import (
	"net/http"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/ci"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/store/storetest"
)

func TestOrganizationApprovalRulesProtectInheritedBranches(t *testing.T) {
	dsn := storetest.PostgresSchema(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	h := newTestHarnessWithDSN(t, dsn)
	ctx := t.Context()
	const password, name = "fixture-password", "governed"
	rootID := h.createUser("approval-root", password, false)
	childID := h.createUser("approval-child", password, false)
	authorID := h.createUser("approval-author", password, false)
	reviewerID := h.createUser("approval-reviewer", password, false)
	h.createUser("approval-outsider", password, false)
	h.createUser("approval-site-admin", password, true)
	rootOwner := h.loginAs("approval-root", password)
	maintainer := h.loginAs("approval-child", password)
	author := h.loginAs("approval-author", password)
	reviewer := h.loginAs("approval-reviewer", password)
	outsider := h.loginAs("approval-outsider", password)
	admin := h.loginAs("approval-site-admin", password)
	root, err := h.store.CreateOrg(ctx, "approval-org", "", rootID)
	if err != nil {
		t.Fatal(err)
	}
	child, err := h.store.CreateSubgroup(ctx, root.ID, "engineering", "", childID)
	if err != nil {
		t.Fatal(err)
	}
	for _, id := range []int64{authorID, reviewerID} {
		if err := h.store.AddOrgMember(ctx, child.ID, id, store.OrgRoleMember); err != nil {
			t.Fatal(err)
		}
	}
	request := func(method, path string, actor *session, body any, status int) string {
		t.Helper()
		got, response := h.req(method, path, actor, body)
		if got != status {
			t.Fatalf("%s %s = %d (%s), want %d", method, path, got, response, status)
		}
		return string(response)
	}
	rule := func(branch string, n int) map[string]any {
		return map[string]any{"branch": branch, "required_approvals": n}
	}
	policy := "/api/groups/merge-approvals?path="
	request(http.MethodPut, policy+url.QueryEscape(root.Path), outsider, rule("", 1), 403)
	request(http.MethodPut, policy+url.QueryEscape(root.Path), rootOwner, rule("", 2), 200)
	request(http.MethodPut, policy+url.QueryEscape(root.Path), rootOwner, rule("release/stable", 1), 200)
	if result := request(http.MethodPut, policy+url.QueryEscape(child.Path), maintainer, rule("", 1), 200); !strings.Contains(result, `"required_approvals":2`) {
		t.Fatalf("child lost inherited parent rule: %s", result)
	}
	api := "/api/repos/" + url.PathEscape(child.Path) + "/" + name
	request(http.MethodPost, "/api/repos", maintainer, map[string]any{"name": name, "owner": child.Path}, 201)
	request(http.MethodPost, api+"/collaborators", maintainer, map[string]string{"username": "approval-outsider", "perm": "write"}, 201)
	request(http.MethodPost, api+"/init", maintainer, map[string]string{"branch": "unprotected"}, 409)
	request(http.MethodPost, api+"/init", author, map[string]string{}, 403)
	request(http.MethodPost, api+"/init", maintainer, map[string]string{}, 201)
	request(http.MethodPut, api+"/files", author, map[string]string{
		"branch": "main", "path": "direct.txt", "content": "must go through review", "message": "Direct write",
	}, 403)
	request(http.MethodPatch, api, maintainer, map[string]any{"is_private": true, "default_branch": "unprotected"}, 409)
	request(http.MethodPost, api+"/transfer", maintainer, map[string]string{"new_owner": "approval-child"}, 403)

	git := h.h.Git
	const workflow = ".forge/workflow.yaml"
	base, err := git.FileEdit(child.Path, name, "main", workflow, "on: [merge_queue]\njobs:\n  validate:\n    steps:\n      - run: true\n",
		"Fixture", "fixture@example.test", "Queue validation workflow")
	if err != nil {
		t.Fatal(err)
	}
	journal, err := gitsvc.NewPushJournal(filepath.Join(h.h.DataDir, "repos"), "")
	if err != nil {
		t.Fatal(err)
	}
	h.h.PushJournal = journal
	h.h.CI = ci.New(ci.Deps{Store: h.store, Git: git, WorkDir: filepath.Join(h.h.DataDir, "ci")})
	create := func(branch, tip string) {
		t.Helper()
		cmd := exec.CommandContext(ctx, "git", "--git-dir", git.Path(child.Path, name), "update-ref", "refs/heads/"+branch, tip)
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("create fixture branch: %v %s", err, out)
		}
	}
	edit := func(branch, value string) string {
		t.Helper()
		head, err := git.FileEdit(child.Path, name, branch, "candidate.txt", value, "Fixture", "fixture@example.test", "Change candidate")
		if err != nil {
			t.Fatal(err)
		}
		return head
	}
	create("release/stable", base)
	request(http.MethodPut, api+"/files", author, map[string]string{
		"branch": "release/stable", "path": "direct.txt", "content": "protected", "message": "Direct write",
	}, 403)
	create("legacy-default", base)
	setRemoteDefault := func(branch string) {
		t.Helper()
		command := exec.CommandContext(ctx, "git", "--git-dir", git.Path(child.Path, name), "symbolic-ref", "HEAD", "refs/heads/"+branch)
		if out, err := command.CombinedOutput(); err != nil {
			t.Fatalf("set fixture HEAD: %v %s", err, out)
		}
	}
	setRemoteDefault("legacy-default")
	request(http.MethodPut, api+"/files", author, map[string]string{
		"branch": "legacy-default", "path": "direct.txt", "content": "protected", "message": "Direct write",
	}, 403)
	setRemoteDefault("main")
	create("feature", base)
	request(http.MethodPut, api+"/files", author, map[string]string{
		"branch": "feature", "path": "feature.txt", "content": "can develop", "message": "Feature work",
	}, 200)
	head := edit("feature", "initial candidate\n")
	pr := api + "/pulls/1"
	request(http.MethodPost, api+"/pulls", author, map[string]string{"title": "Policy change", "source_branch": "feature", "target_branch": "main"}, 201)
	approve := func(pr string, who *session, head string, status int) {
		t.Helper()
		request(http.MethodPost, pr+"/reviews/submit", who, map[string]string{"verdict": "approve", "head_sha": head}, status)
	}
	approve(pr, reviewer, "", 400)
	approve(pr, author, head, 201)
	approve(pr, outsider, head, 201)
	approve(pr, maintainer, head, 201)
	if result := request(http.MethodPost, pr+"/action", admin, map[string]string{"action": "merge"}, 403); !strings.Contains(result, "have 1") {
		t.Fatalf("self approval or collaborator counted: %s", result)
	}
	approve(pr, reviewer, head, 201)
	head = edit("feature", "revised candidate\n")
	request(http.MethodPost, pr+"/action", admin, map[string]string{"action": "merge"}, 403)
	approve(pr, maintainer, head, 201)
	approve(pr, reviewer, head, 201)
	request(http.MethodPost, pr+"/action", maintainer, map[string]string{"action": "merge"}, 200)
	if got, _ := git.BranchCommit(child.Path, name, "main"); got != head {
		t.Fatalf("main landed at %s, want %s", got, head)
	}

	create("automatic", head)
	head = edit("automatic", "automatically merged candidate\n")
	request(http.MethodPost, api+"/pulls", author, map[string]string{"title": "Automatic merge after approvals", "source_branch": "automatic", "target_branch": "main"}, 201)
	pr = api + "/pulls/2"
	request(http.MethodPut, pr+"/auto-merge", admin, map[string]string{"style": "ff"}, 200)
	approve(pr, maintainer, head, 201)
	if result := request(http.MethodGet, pr, admin, nil, 200); !strings.Contains(result, `"state":"open"`) {
		t.Fatalf("auto-merge did not wait for both organization approvals: %s", result)
	}
	approve(pr, reviewer, head, 201)
	for deadline := time.Now().Add(5 * time.Second); ; {
		if result := request(http.MethodGet, pr, admin, nil, 200); strings.Contains(result, `"state":"merged"`) {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("last organization approval did not release auto-merge")
		}
		time.Sleep(20 * time.Millisecond)
	}
	create("next", head)
	queuedHead := edit("next", "next candidate\n")
	request(http.MethodPut, api+"/merge-queue", maintainer, map[string]string{"branch": "main", "workflow": workflow}, 200)
	request(http.MethodPost, api+"/pulls", author, map[string]string{"title": "Next policy change", "source_branch": "next", "target_branch": "main"}, 201)
	pr = api + "/pulls/3"
	approve(pr, maintainer, queuedHead, 201)
	request(http.MethodPut, pr+"/merge-queue", maintainer, nil, 403)
	approve(pr, reviewer, queuedHead, 201)
	request(http.MethodPut, pr+"/merge-queue", maintainer, nil, 202)
	if err := h.h.pulls.ProcessMergeQueue(ctx); err != nil {
		t.Fatal(err)
	}
	repo, err := h.store.GetRepo(ctx, child.Path, name)
	if err != nil {
		t.Fatal(err)
	}
	runs, err := h.store.ListPipelines(ctx, repo.ID, 10)
	if err != nil || len(runs) != 1 {
		t.Fatalf("expected one validation pipeline: %v %v", runs, err)
	}
	if err := h.store.RemoveOrgMember(ctx, child.ID, reviewerID); err != nil {
		t.Fatal(err)
	}
	if err := h.store.UpdatePipelineStatus(ctx, runs[0].ID, "success"); err != nil {
		t.Fatal(err)
	}
	if err := h.h.pulls.ProcessMergeQueue(ctx); err != nil {
		t.Fatal(err)
	}
	if result := request(http.MethodGet, pr, admin, nil, 200); !strings.Contains(result, "have 1") {
		t.Fatalf("a removed member's approval remained eligible: %s", result)
	}
	if got, _ := git.BranchCommit(child.Path, name, "main"); got != head {
		t.Fatalf("main published the queued commit after membership changed: %s", got)
	}
}
