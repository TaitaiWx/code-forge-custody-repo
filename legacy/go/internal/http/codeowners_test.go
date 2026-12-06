package http

import (
	"net/http"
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

func TestProtectedPathsNeedCurrentCodeOwnerApproval(t *testing.T) {
	dsn := storetest.PostgresSchema(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	h := newTestHarnessWithDSN(t, dsn)
	ctx := t.Context()
	const password = "fixture-password"
	const owner, name = "policy-team", "protected-paths"
	const api = "/api/repos/" + owner + "/" + name
	maintainerID := h.createUser("policy-maintainer", password, false)
	authorID := h.createUser("policy-author", password, false)
	reviewerID := h.createUser("policy-reviewer", password, false)
	h.createUser("policy-admin", password, true)
	maintainer := h.loginAs("policy-maintainer", password)
	author := h.loginAs("policy-author", password)
	reviewer := h.loginAs("policy-reviewer", password)
	admin := h.loginAs("policy-admin", password)
	org, err := h.store.CreateOrg(ctx, owner, "", maintainerID)
	if err != nil {
		t.Fatal(err)
	}
	for _, user := range []int64{authorID, reviewerID} {
		if err := h.store.AddOrgMember(ctx, org.ID, user, store.OrgRoleMember); err != nil {
			t.Fatal(err)
		}
	}
	team, err := h.store.CreateSubgroup(ctx, org.ID, "security", "", reviewerID)
	if err != nil {
		t.Fatal(err)
	}
	if err := h.store.AddOrgMember(ctx, team.ID, authorID, store.OrgRoleMember); err != nil {
		t.Fatal(err)
	}
	request := func(method, path string, actor *session, body any, status int) string {
		t.Helper()
		got, response := h.req(method, path, actor, body)
		if got != status {
			t.Fatalf("%s %s = %d (%s), want %d", method, path, got, response, status)
		}
		return string(response)
	}
	request(http.MethodPost, "/api/repos", maintainer, map[string]any{"owner": owner, "name": name}, 201)
	git := h.h.Git
	_, err = git.InitFirstCommit(owner, name, "main", "README.md", "# Policy fixture\n",
		"Policy fixture", "fixture@example.test", "Initialize repository")
	if err != nil {
		t.Fatal(err)
	}
	const workflow = ".forge/workflow.yaml"
	base, err := git.FileEdit(owner, name, "main", workflow, "on: [merge_queue]\njobs:\n  build:\n    steps:\n      - run: echo reviewed\n",
		"Fixture", "fixture@example.test", "Set validation workflow")
	if err != nil {
		t.Fatal(err)
	}
	journal, err := gitsvc.NewPushJournal(filepath.Join(h.h.DataDir, "repos"), "")
	if err != nil {
		t.Fatal(err)
	}
	h.h.PushJournal = journal
	h.h.CI = ci.New(ci.Deps{Store: h.store, Git: git, WorkDir: filepath.Join(h.h.DataDir, "ci")})
	createBranch := func(nameOfBranch, sha string) {
		t.Helper()
		branch := exec.CommandContext(ctx, "git", "--git-dir", git.Path(owner, name), "update-ref", "refs/heads/"+nameOfBranch, sha)
		if out, err := branch.CombinedOutput(); err != nil {
			t.Fatalf("create source branch: %v %s", err, out)
		}
	}
	edit := func(branch, path, text string) string {
		t.Helper()
		head, err := git.FileEdit(owner, name, branch, path, text, "Fixture", "fixture@example.test", "Update config")
		if err != nil {
			t.Fatal(err)
		}
		return head
	}
	request(http.MethodPost, api+"/protections", maintainer, map[string]any{"pattern": "*", "require_pr": false}, 201)
	request(http.MethodPost, api+"/protections", maintainer, map[string]any{
		"pattern": "main", "require_codeowner_review": true, "block_deletion": true,
	}, 201)
	if result := request(http.MethodGet, api+"/protections", maintainer, nil, 200); !strings.Contains(result, `"require_codeowner_review":true`) {
		t.Fatalf("configured protection missing from response: %s", result)
	}
	request(http.MethodPut, api+"/files", author, map[string]string{
		"branch": "main", "path": "config/direct.yml", "content": "policy: direct\n", "message": "Edit protected branch",
	}, 403)
	createBranch("bootstrap", base)
	base = edit("bootstrap", ".forge/CODEOWNERS", "/config/** @policy-team/security\n")
	request(http.MethodPost, api+"/pulls", author, map[string]string{
		"title": "Add initial policy", "source_branch": "bootstrap", "target_branch": "main",
	}, 201)
	request(http.MethodPost, api+"/pulls/1/action", admin, map[string]string{"action": "merge"}, 403)
	request(http.MethodPost, api+"/pulls/1/reviews/submit", maintainer, map[string]string{
		"verdict": "approve", "head_sha": base,
	}, 201)
	request(http.MethodPost, api+"/pulls/1/action", admin, map[string]string{"action": "merge"}, 200)

	createBranch("feature", base)
	head := edit("feature", "config/build.yml", "policy: reviewed\n")
	request(http.MethodPost, api+"/pulls", author, map[string]string{
		"title": "Review the configuration", "source_branch": "feature", "target_branch": "main",
	}, 201)
	const merge = api + "/pulls/2/action"
	const review = api + "/pulls/2/reviews/submit"
	doMerge := func(actor *session, status int) {
		t.Helper()
		request(http.MethodPost, merge, actor, map[string]string{"action": "merge"}, status)
	}
	approve := func(actor *session, sha string, status int) {
		t.Helper()
		request(http.MethodPost, review, actor, map[string]string{"verdict": "approve", "head_sha": sha}, status)
	}
	doMerge(admin, 403)
	approve(reviewer, base, 409)
	approve(author, head, 201)
	doMerge(maintainer, 403)
	approve(reviewer, head, 201)
	head = edit("feature", "config/build.yml", "policy: revised\n")
	if result := request(http.MethodGet, api+"/prs/2/reviewers", maintainer, nil, 200); !strings.Contains(result, `"stale":true`) {
		t.Fatalf("previous decision should be shown as stale: %s", result)
	}
	doMerge(maintainer, 403)
	approve(reviewer, head, 201)
	doMerge(maintainer, 200)
	if got, err := git.BranchCommit(owner, name, "main"); err != nil || got != head {
		t.Fatalf("target = %s (%v), want approved commit %s", got, err, head)
	}

	// Unowned policy files still need a repository administrator's review.
	createBranch("ownership-update", head)
	head = edit("ownership-update", ".github/CODEOWNERS", "/docs/** @policy-maintainer\n")
	request(http.MethodPost, api+"/pulls", author, map[string]string{
		"title": "Add ownership metadata", "source_branch": "ownership-update", "target_branch": "main",
	}, 201)
	request(http.MethodPost, api+"/pulls/3/action", admin, map[string]string{"action": "merge"}, 403)
	request(http.MethodPost, api+"/pulls/3/reviews/submit", maintainer, map[string]string{
		"verdict": "approve", "head_sha": head,
	}, 201)
	request(http.MethodPost, api+"/pulls/3/action", admin, map[string]string{"action": "merge"}, 200)

	createBranch("automatic", head)
	head = edit("automatic", "config/automatic.yml", "policy: automatic\n")
	request(http.MethodPost, api+"/pulls", author, map[string]string{
		"title": "Merge after approval", "source_branch": "automatic", "target_branch": "main",
	}, 201)
	request(http.MethodPut, api+"/pulls/4/auto-merge", maintainer, map[string]string{"style": "ff"}, 200)
	if result := request(http.MethodGet, api+"/pulls/4", admin, nil, 200); !strings.Contains(result, `"state":"open"`) {
		t.Fatalf("automatic merge did not wait for review: %s", result)
	}
	request(http.MethodPost, api+"/pulls/4/reviews/submit", reviewer, map[string]string{
		"verdict": "approve", "head_sha": head,
	}, 201)
	for deadline := time.Now().Add(5 * time.Second); ; {
		if result := request(http.MethodGet, api+"/pulls/4", admin, nil, 200); strings.Contains(result, `"state":"merged"`) {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("automatic merge was not retried after the last approval")
		}
		time.Sleep(20 * time.Millisecond)
	}

	// A successful validation pipeline still requires current group approval.
	createBranch("queue-review", head)
	queuedHead := edit("queue-review", "config/publish.yml", "policy: queued\n")
	request(http.MethodPut, api+"/merge-queue", maintainer, map[string]string{"branch": "main", "workflow": workflow}, 200)
	request(http.MethodPost, api+"/pulls", author, map[string]string{
		"title": "Queue an approved change", "source_branch": "queue-review", "target_branch": "main",
	}, 201)
	request(http.MethodPut, api+"/pulls/5/merge-queue", admin, nil, 403)
	request(http.MethodPost, api+"/pulls/5/reviews/submit", reviewer, map[string]string{
		"verdict": "approve", "head_sha": queuedHead,
	}, 201)
	request(http.MethodPut, api+"/pulls/5/merge-queue", admin, nil, 202)
	if err := h.h.pulls.ProcessMergeQueue(ctx); err != nil {
		t.Fatal(err)
	}
	repo, err := h.store.GetRepo(ctx, owner, name)
	if err != nil {
		t.Fatal(err)
	}
	pipelines, err := h.store.ListPipelines(ctx, repo.ID, 10)
	if err != nil || len(pipelines) != 1 {
		t.Fatalf("expected one queue validation pipeline: %v (%v)", pipelines, err)
	}
	if err := h.store.RemoveOrgMember(ctx, team.ID, reviewerID); err != nil {
		t.Fatal(err)
	}
	if err := h.store.UpdatePipelineStatus(ctx, pipelines[0].ID, "success"); err != nil {
		t.Fatal(err)
	}
	if err := h.h.pulls.ProcessMergeQueue(ctx); err != nil {
		t.Fatal(err)
	}
	if result := request(http.MethodGet, api+"/pulls/5", admin, nil, 200); !strings.Contains(result, "code owner approval required") {
		t.Fatalf("revoked reviewer did not block queued publication: %s", result)
	}
	if got, err := git.BranchCommit(owner, name, "main"); err != nil || got != head {
		t.Fatalf("target changed after reviewer revocation: %s (%v)", got, err)
	}

	// A path that already matches on both branches is unchanged by the candidate.
	edit("main", "config/publish.yml", "policy: queued\n")
	edit("queue-review", "docs/queue.txt", "An unowned change\n")
	request(http.MethodPut, api+"/pulls/5/merge-queue", admin, nil, 202)
}
