package http

import (
	"encoding/json"
	"fmt"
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

func TestPullRequestMergeWaitsForRepositoryLock(t *testing.T) {
	dsn := storetest.PostgresSchema(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	h := newTestHarnessWithDSN(t, dsn)
	ctx := t.Context()
	const owner, name = "merge-lock-owner", "merge-lock"
	const api = "/api/repos/" + owner + "/" + name
	h.createUser(owner, "test-password", false)
	maintainer := h.loginAs(owner, "test-password")
	if status, body := h.req(http.MethodPost, "/api/repos", maintainer, map[string]string{"name": name}); status != http.StatusCreated {
		t.Fatalf("create repository = %d %s", status, body)
	}
	git := h.h.Git
	base, err := git.InitFirstCommit(owner, name, "main", "README.md", "base\n", "Fixture", "ci@example.test", "base")
	if err != nil {
		t.Fatal(err)
	}
	cmd := exec.CommandContext(ctx, "git", "--git-dir", git.Path(owner, name), "update-ref", "refs/heads/change", base)
	if output, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("create change branch: %v: %s", err, output)
	}
	head, err := git.FileEdit(owner, name, "change", "README.md", "proposal\n", "Fixture", "ci@example.test", "proposal")
	if err != nil {
		t.Fatal(err)
	}
	if status, body := h.req(http.MethodPost, api+"/prs", maintainer, map[string]string{
		"title": "Review and merge", "source_branch": "change", "target_branch": "main",
	}); status != http.StatusCreated {
		t.Fatalf("open pull request = %d %s", status, body)
	}
	repo, err := h.store.GetRepo(ctx, owner, name)
	if err != nil {
		t.Fatal(err)
	}
	lock, err := git.LockMergeQueue(ctx, repo.ID)
	if err != nil {
		t.Fatal(err)
	}
	defer lock.Close()
	type response struct {
		status int
		body   []byte
	}
	results := make(chan response, 1)
	go func() {
		status, body := h.req(http.MethodPost, api+"/prs/1/action", maintainer, map[string]string{"action": "merge"})
		results <- response{status, body}
	}()
	select {
	case got := <-results:
		t.Fatalf("merge returned while the repository lock was held: %d %s", got.status, got.body)
	case <-time.After(400 * time.Millisecond):
	}
	if err := lock.Close(); err != nil {
		t.Fatal(err)
	}
	select {
	case got := <-results:
		if got.status != http.StatusOK {
			t.Fatalf("merge did not complete after the lock was released: %d %s", got.status, got.body)
		}
	case <-time.After(6 * time.Second):
		t.Fatal("timed out waiting for the merge to finish")
	}
	if got, err := git.BranchCommit(owner, name, "main"); err != nil || got != head {
		t.Fatalf("main = %q, want %q: %v", got, head, err)
	}
}

func TestCrossForkMergeQueueValidatesTheCurrentReviewedHead(t *testing.T) {
	dsn := storetest.PostgresSchema(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	h := newTestHarnessWithDSN(t, dsn)
	ctx := t.Context()
	const owner, contributor, name = "fork-queue-owner", "fork-contributor", "project"
	const api = "/api/repos/" + owner + "/" + name
	const workflowPath = ".forge/workflow.yaml"
	const workflow = "on: [merge_queue]\njobs:\n  build:\n    runs-on: [self-hosted, fork-validation]\n    steps:\n      - run: test -f contribution.txt\n"
	h.createUser(owner, "test-password", false)
	h.createUser(contributor, "test-password", false)
	maintainer := h.loginAs(owner, "test-password")
	author := h.loginAs(contributor, "test-password")
	request := func(method, path string, actor *session, payload any, want int) string {
		t.Helper()
		status, body := h.req(method, path, actor, payload)
		if status != want {
			t.Fatalf("%s %s = %d %s, want %d", method, path, status, body, want)
		}
		return string(body)
	}
	request(http.MethodPost, "/api/repos", maintainer, map[string]any{"name": name, "is_private": false}, 201)
	git := h.h.Git
	_, err := git.InitFirstCommit(owner, name, "main", workflowPath, workflow, "Fixture", "ci@example.test", "CI")
	if err != nil {
		t.Fatal(err)
	}
	const unsafeWorkflow = ".forge/local.yaml"
	base, err := git.FileEdit(owner, name, "main", unsafeWorkflow,
		"on: [merge_queue]\njobs:\n  local:\n    steps:\n      - run: true\n", "Fixture", "ci@example.test", "Local validation")
	if err != nil {
		t.Fatal(err)
	}
	request(http.MethodPost, api+"/fork", author, nil, 201)
	repo, err := h.store.GetRepo(ctx, owner, name)
	if err != nil {
		t.Fatal(err)
	}
	journal, err := gitsvc.NewPushJournal(filepath.Join(h.h.DataDir, "repos"), "")
	if err != nil {
		t.Fatal(err)
	}
	h.h.PushJournal = journal
	h.h.CI = ci.New(ci.Deps{Store: h.store, Git: git, WorkDir: filepath.Join(h.h.DataDir, "ci")})
	protection, err := h.store.CreateProtection(ctx, repo.ID, "main", true, true, true)
	if err != nil {
		t.Fatal(err)
	}
	if err = h.store.UpdateProtectionRules(ctx, protection, repo.ID, store.ProtectionRules{RequiredApprovals: 1}); err != nil {
		t.Fatal(err)
	}
	edit := func(branchOwner, path, content string) string {
		t.Helper()
		sha, err := git.FileEdit(branchOwner, name, "main", path, content, "Fixture", "ci@example.test", path)
		if err != nil {
			t.Fatal(err)
		}
		return sha
	}
	head := edit(contributor, "contribution.txt", "original proposal\n")
	request(http.MethodPost, api+"/cross-fork-prs", author, map[string]string{
		"title": "Queue a fork contribution", "source_owner": contributor, "source_name": name, "source_branch": "main",
	}, 201)
	const pr = api + "/pulls/1"
	request(http.MethodPut, api+"/merge-queue", maintainer, map[string]string{"branch": "main", "workflow": unsafeWorkflow}, 200)
	if result := request(http.MethodPut, pr+"/merge-queue", maintainer, nil, 409); !strings.Contains(result, "self-hosted runner") {
		t.Fatalf("local workflow must be rejected before queueing: %s", result)
	}
	request(http.MethodPut, api+"/merge-queue", maintainer, map[string]string{"branch": "main", "workflow": workflowPath}, 200)
	request(http.MethodPut, pr+"/merge-queue", maintainer, nil, 403)
	approve := func(sha string) {
		t.Helper()
		request(http.MethodPost, pr+"/reviews/submit", maintainer, map[string]string{"verdict": "approve", "head_sha": sha}, 201)
	}
	approve(head)
	request(http.MethodPut, pr+"/merge-queue", maintainer, nil, 202)
	check := func() {
		t.Helper()
		if err := h.h.pulls.ProcessMergeQueue(ctx); err != nil {
			t.Fatal(err)
		}
	}
	check()
	latestRun := func() *store.Pipeline {
		t.Helper()
		runs, err := h.store.ListPipelines(ctx, repo.ID, 10)
		if err != nil || len(runs) == 0 {
			t.Fatalf("expected validation run: %v, %v", runs, err)
		}
		return runs[0]
	}
	first := latestRun()
	originalHead := head
	reset := exec.CommandContext(ctx, "git", "--git-dir", git.Path(contributor, name),
		"update-ref", "refs/heads/main", base, originalHead)
	if out, err := reset.CombinedOutput(); err != nil {
		t.Fatalf("replace the fork branch history: %v %s", err, out)
	}
	head = edit(contributor, "contribution.txt", "revised proposal\n")
	request(http.MethodPost, api+"/cross-fork-prs", author, map[string]string{
		"title": "Open a second review", "source_owner": contributor, "source_name": name, "source_branch": "main",
	}, 201)
	if diff := request(http.MethodGet, pr+"/diff", maintainer, nil, 200); !strings.Contains(diff, originalHead) || strings.Contains(diff, head) {
		t.Fatalf("a second PR should not update the original review snapshot: %s", diff)
	}
	markSuccess := func(id int64) {
		t.Helper()
		if err := h.store.UpdatePipelineStatus(ctx, id, "success"); err != nil {
			t.Fatal(err)
		}
	}
	markSuccess(first.ID)
	check()
	if result := request(http.MethodGet, pr, maintainer, nil, 200); !strings.Contains(result, "fork branch changed") {
		t.Fatalf("expected source change to invalidate the queue entry: %s", result)
	}
	if got, _ := git.BranchCommit(owner, name, "main"); got != base {
		t.Fatalf("validation of the old fork head published %s", got)
	}
	request(http.MethodPut, pr+"/merge-queue", maintainer, nil, 409)
	request(http.MethodPost, pr+"/refresh-fork", maintainer, nil, 403)
	request(http.MethodPost, pr+"/refresh-fork", author, nil, 200)
	if diff := request(http.MethodGet, pr+"/diff", maintainer, nil, 200); !strings.Contains(diff, head) {
		t.Fatalf("PR diff does not show the refreshed commit: %s", diff)
	}
	request(http.MethodPut, pr+"/merge-queue", maintainer, nil, 403)
	approve(head)
	request(http.MethodPut, pr+"/merge-queue", maintainer, nil, 202)
	check()
	second := latestRun()
	if second.ID == first.ID || second.WorkflowSHA != base || second.CommitSHA == head {
		t.Fatalf("new run did not validate a fresh candidate using the target's workflow: %+v", second)
	}
	markSuccess(second.ID)
	check()
	if got, _ := git.BranchCommit(owner, name, "main"); got != second.CommitSHA {
		t.Fatalf("main = %s, want candidate tested by CI %s", got, second.CommitSHA)
	}
	if result := request(http.MethodGet, pr, maintainer, nil, 200); !strings.Contains(result, `"status":"merged"`) {
		t.Fatalf("cross-fork queue did not finalize the PR: %s", result)
	}
	const anotherPR = api + "/pulls/2"
	request(http.MethodPost, anotherPR+"/reviews/submit", maintainer, map[string]string{"verdict": "approve", "head_sha": head}, 201)
	request(http.MethodPut, anotherPR+"/merge-queue", maintainer, nil, 202)
	forkRepo, err := h.store.GetRepo(ctx, contributor, name)
	if err != nil {
		t.Fatal(err)
	}
	if err := h.store.SoftDeleteRepo(ctx, forkRepo.ID); err != nil {
		t.Fatal(err)
	}
	check()
	if result := request(http.MethodGet, anotherPR, maintainer, nil, 200); !strings.Contains(result, `"status":"canceled"`) || !strings.Contains(result, "no longer available") {
		t.Fatalf("deleting the source should cancel its active queue entry: %s", result)
	}
}

func TestMergeQueueTestsMergedCommitInOrder(t *testing.T) {
	dsn := storetest.PostgresSchema(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	h := newTestHarnessWithDSN(t, dsn)
	ctx := t.Context()
	h.createUser("queue-owner", "test-password", false)
	reviewerID := h.createUser("queue-reviewer", "test-password", false)
	sess := h.loginAs("queue-owner", "test-password")
	request := func(method, path string, payload any, want int) []byte {
		t.Helper()
		status, body := h.req(method, path, sess, payload)
		if status != want {
			t.Fatalf("%s %s = %d %s, want %d", method, path, status, body, want)
		}
		return body
	}
	const owner, name = "queue-owner", "queue-fixture"
	const api = "/api/repos/" + owner + "/" + name
	const workflowPath = ".forge/workflow.yaml"
	const workflow = "jobs:\n  build:\n    steps:\n      - run: test -f first.txt\n"
	request(http.MethodPost, "/api/repos", map[string]any{"name": name, "is_private": true}, 201)
	repo, err := h.store.GetRepo(ctx, owner, name)
	if err != nil {
		t.Fatal(err)
	}
	base, err := h.h.Git.InitFirstCommit(owner, name, "main", workflowPath, workflow, "Fixture", "ci@example.test", "CI")
	if err != nil {
		t.Fatal(err)
	}
	createBranch := func(branch, file string) string {
		t.Helper()
		cmd := exec.CommandContext(ctx, "git", "--git-dir", h.h.Git.Path(owner, name), "update-ref", "refs/heads/"+branch, base)
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("create branch: %v %s", err, out)
		}
		sha, err := h.h.Git.FileEdit(owner, name, branch, file, "fixture\n", "Fixture", "ci@example.test", file)
		if err != nil {
			t.Fatal(err)
		}
		return sha
	}
	firstHead := createBranch("first", "first.txt")
	secondHead := createBranch("second", "second.txt")
	for _, branch := range []string{"first", "second"} {
		request(http.MethodPost, api+"/pulls", map[string]string{"title": branch, "source_branch": branch, "target_branch": "main"}, 201)
	}
	dir := h.h.DataDir
	journal, err := gitsvc.NewPushJournal(filepath.Join(dir, "repos"), "")
	if err != nil {
		t.Fatal(err)
	}
	h.h.PushJournal = journal
	h.h.CI = ci.New(ci.Deps{Store: h.store, Git: h.h.Git, WorkDir: filepath.Join(dir, "ci")})
	queue := api + "/merge-queue"
	request(http.MethodPut, queue, map[string]string{"branch": "main", "workflow": workflowPath}, 200)
	request(http.MethodPost, api+"/pulls/1/action", map[string]string{"action": "merge"}, 409)
	request(http.MethodPut, api+"/pulls/1/auto-merge", map[string]string{"style": "ff"}, 409)
	protection, err := h.store.CreateProtection(ctx, repo.ID, "main", true, true, true)
	if err != nil {
		t.Fatal(err)
	}
	if err := h.store.UpdateProtectionRules(ctx, protection, repo.ID, store.ProtectionRules{
		RequiredApprovals: 1, DismissStaleOnPush: true,
	}); err != nil {
		t.Fatal(err)
	}
	if err := h.store.AddCollaborator(ctx, repo.ID, reviewerID, "write"); err != nil {
		t.Fatal(err)
	}
	approve := func(number int, head string) {
		t.Helper()
		pr, err := h.store.GetPR(ctx, repo.ID, number)
		if err != nil {
			t.Fatal(err)
		}
		if _, _, err := h.store.SubmitPRReview(ctx, pr.ID, reviewerID, "approve", "reviewed", head, nil); err != nil {
			t.Fatal(err)
		}
	}
	approve(1, base)
	request(http.MethodPut, api+"/pulls/1/merge-queue", nil, 403)
	approve(1, firstHead)
	approve(2, secondHead)
	request(http.MethodPut, api+"/pulls/1/merge-queue", nil, 202)
	request(http.MethodPut, api+"/pulls/2/merge-queue", nil, 202)
	request(http.MethodPut, api+"/pulls/1/merge-queue", nil, 202)
	if err := h.h.pulls.ProcessMergeQueue(ctx); err != nil {
		t.Fatal(err)
	}
	pipelines := func() []*store.Pipeline {
		t.Helper()
		got, err := h.store.ListPipelines(ctx, repo.ID, 20)
		if err != nil {
			t.Fatal(err)
		}
		return got
	}
	runs := pipelines()
	if len(runs) != 1 || runs[0].Trigger != "merge_queue" || runs[0].CommitSHA == firstHead {
		t.Fatalf("first run must validate a merge result: %+v", runs)
	}
	first := runs[0]
	branch := func(want string) {
		t.Helper()
		sha, err := h.h.Git.BranchCommit(owner, name, "main")
		if err != nil || sha != want {
			t.Fatalf("main = %s %v, want %s", sha, err, want)
		}
	}
	branch(base)
	// Simulate a target update already in flight when the queue was enabled.
	newBase, err := h.h.Git.FileEdit(owner, name, "main", "new-base.txt", "base advanced\n",
		"Fixture", "ci@example.test", "Target advanced")
	if err != nil {
		t.Fatal(err)
	}
	if err := h.store.UpdatePipelineStatus(ctx, first.ID, "success"); err != nil {
		t.Fatal(err)
	}
	if err := h.h.pulls.ProcessMergeQueue(ctx); err != nil {
		t.Fatal(err)
	}
	branch(newBase)
	stale := first
	runs = pipelines()
	if len(runs) != 2 {
		t.Fatalf("target advancement should restart validation: %d runs", len(runs))
	}
	for _, run := range runs {
		if run.ID != stale.ID {
			first = run
		}
	}
	if first.WorkflowSHA != newBase || first.CommitSHA == stale.CommitSHA {
		t.Fatalf("replacement run was not pinned to new target: %+v", first)
	}
	if err := h.store.UpdatePipelineStatus(ctx, first.ID, "success"); err != nil {
		t.Fatal(err)
	}
	if err := h.h.pulls.ProcessMergeQueue(ctx); err != nil {
		t.Fatal(err)
	}
	branch(first.CommitSHA)
	if err := h.h.pulls.ProcessMergeQueue(ctx); err != nil {
		t.Fatal(err)
	}
	runs = pipelines()
	if len(runs) != 3 {
		t.Fatalf("second PR should now be checked: %d runs", len(runs))
	}
	var second *store.Pipeline
	for _, run := range runs {
		if run.ID != first.ID && run.ID != stale.ID {
			second = run
		}
	}
	if second.CommitSHA == secondHead {
		t.Fatal("second run tested only its source branch")
	}
	for _, file := range []string{"first.txt", "second.txt"} {
		if _, err := h.h.Git.Blob(owner, name, second.CommitSHA, file); err != nil {
			t.Fatalf("second candidate lacks %s: %v", file, err)
		}
	}
	if err := h.store.UpdatePipelineStatus(ctx, second.ID, "failure"); err != nil {
		t.Fatal(err)
	}
	if err := h.h.pulls.ProcessMergeQueue(ctx); err != nil {
		t.Fatal(err)
	}
	branch(first.CommitSHA)
	req := fmt.Sprintf("%s?branch=main", queue)
	var entries []struct {
		Status string `json:"status"`
	}
	body := request(http.MethodGet, req, nil, 200)
	if err := json.Unmarshal(body, &entries); err != nil || len(entries) != 2 ||
		entries[0].Status != "failed" || entries[1].Status != "merged" {
		t.Fatalf("queue history = %s %v", body, err)
	}
}
