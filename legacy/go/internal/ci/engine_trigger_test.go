package ci

import (
	"context"
	"errors"
	"strings"
	"sync"
	"testing"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
)

// Tests for the triggerWith / TriggerPush state machine that exercise:
//   - workflow file resolution (.forge/* + .github/workflows/*)
//   - trigger filtering (workflow's `on:` clause)
//   - matrix expansion into one job per combo
//   - parse-error tolerance (one bad workflow doesn't block the others)
//
// Powered by the fake git+store harness — no SQLite, no subprocesses,
// no real file system. The whole state machine runs in microseconds.

// fakeGit is a per-test minimal git.Service substitute.
type fakeGit struct {
	mu       sync.Mutex
	blobs    map[string][]byte // key: "<owner>/<name>:<ref>:<path>"
	dirs     map[string][]string
	branches map[string][]gitsvc.Branch
}

func newFakeGit() *fakeGit {
	return &fakeGit{
		blobs:    map[string][]byte{},
		dirs:     map[string][]string{},
		branches: map[string][]gitsvc.Branch{},
	}
}

func (g *fakeGit) Path(owner, name string) string { return "/dev/null/" + owner + "/" + name }

func (g *fakeGit) Blob(owner, name, ref, path string) ([]byte, error) {
	g.mu.Lock()
	defer g.mu.Unlock()
	data, ok := g.blobs[owner+"/"+name+":"+ref+":"+path]
	if !ok {
		return nil, errors.New("blob not found")
	}
	return data, nil
}

func (g *fakeGit) Branches(owner, name string) ([]gitsvc.Branch, error) {
	g.mu.Lock()
	defer g.mu.Unlock()
	return g.branches[owner+"/"+name], nil
}

func (g *fakeGit) BranchCommit(owner, name, branch string) (string, error) {
	g.mu.Lock()
	defer g.mu.Unlock()
	for _, ref := range g.branches[owner+"/"+name] {
		if ref.Name == branch {
			return ref.Commit, nil
		}
	}
	return "", gitsvc.ErrNotFound
}

func (g *fakeGit) ListDir(owner, name, ref, dir string) []string {
	g.mu.Lock()
	defer g.mu.Unlock()
	return g.dirs[owner+"/"+name+":"+ref+":"+dir]
}

func (g *fakeGit) LastPathChange(_ context.Context, _, _, head, _ string) (string, error) {
	return head, nil
}

// Seed helpers ----------------------------------------------------------

func (g *fakeGit) addBlob(owner, name, ref, path, body string) {
	g.mu.Lock()
	defer g.mu.Unlock()
	g.blobs[owner+"/"+name+":"+ref+":"+path] = []byte(body)
}

func (g *fakeGit) addWorkflowsDir(owner, name, ref string, files ...string) {
	g.mu.Lock()
	defer g.mu.Unlock()
	g.dirs[owner+"/"+name+":"+ref+":.github/workflows"] = files
}

// newEngineWithFakes wires Engine to both fake store + fake git.
func newEngineWithFakes(t *testing.T) (*Engine, *fakeStore, *fakeGit) {
	t.Helper()
	fs := newFakeStore()
	fg := newFakeGit()
	e := New(Deps{
		Store:   fs,
		Git:     fg,
		WorkDir: t.TempDir(),
		Workers: 1,
	})
	return e, fs, fg
}

// helper to assert at least one CreatePipeline event in the fake store audit.
func storeHasEvent(fs *fakeStore, substr string) bool {
	for _, e := range fs.log {
		if strings.Contains(e, substr) {
			return true
		}
	}
	return false
}

// ---- TriggerPush: happy path with single workflow file ----------------

const simpleWorkflow = `name: ci
on: push
jobs:
  build:
    image: alpine
    steps:
      - run: echo hi
`

func TestTriggerPush_SimpleWorkflowCreatesPipelineAndJob(t *testing.T) {
	e, fs, fg := newEngineWithFakes(t)
	fs.seedRepo(7, "alice", "myrepo", "main")
	repo := &store.Repo{ID: 7, OwnerUsername: "alice", Name: "myrepo"}
	fg.addWorkflowsDir("alice", "myrepo", "sha1", "ci.yml")
	fg.addBlob("alice", "myrepo", "sha1", ".github/workflows/ci.yml", simpleWorkflow)

	pid, err := e.TriggerPush(context.Background(), repo, "refs/heads/main", "sha1")
	if err != nil {
		t.Fatalf("TriggerPush: %v", err)
	}
	if pid == 0 {
		t.Fatal("returned pipelineID == 0")
	}
	// Pipeline + at least one Job were created.
	if !storeHasEvent(fs, "CreatePipeline:") {
		t.Errorf("no CreatePipeline event in audit: %v", fs.log)
	}
	if !storeHasEvent(fs, "CreateJobFull:build") {
		t.Errorf("no build job created: %v", fs.log)
	}
}

// Trigger filter: a workflow with `on: pull_request` should NOT fire on push.
const prOnlyWorkflow = `name: pr-only
on: pull_request
jobs:
  test:
    image: alpine
    steps:
      - run: echo pr
`

func TestPullRequestTriggerFiltersOnTargetAndChangedPaths(t *testing.T) {
	const workflow = `name: test
on:
  pull_request:
    types: [opened, synchronize]
    branches: ['release/**', '!release/retired/**']
    paths: ['src/**/*.go', '!src/generated/**']
jobs:
  build:
    steps:
      - run: echo hello
`
	for _, tc := range []struct {
		name, action, target, changed string
		fires                         bool
	}{
		{"release PR opening", "opened", "release/1.0", "src/shard/reader.go", true},
		{"zero subdirectories", "synchronize", "release/1.0", "src/main.go", true},
		{"excluded release", "opened", "release/retired/1.0", "src/main.go", false},
		{"ignored generated file", "opened", "release/1.0", "src/generated/table.go", false},
		{"no matching changed path", "opened", "release/1.0", "docs/README.md", false},
		{"unlisted action", "reopened", "release/1.0", "src/main.go", false},
		{"source matches but target does not", "opened", "main", "src/main.go", false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			e, _, git := newEngineWithFakes(t)
			repo := &store.Repo{ID: 1, OwnerUsername: "alice", Name: "project"}
			git.addBlob(repo.OwnerUsername, repo.Name, "pinned", ".forge/workflow.yaml", workflow)
			id, err := e.TriggerPullRequest(context.Background(), repo, PullRequestEvent{
				SourceBranch: "release/feature",
				TargetBranch: tc.target,
				HeadSHA:      "pinned",
				Action:       tc.action,
				Paths:        []string{tc.changed},
			})
			if err != nil || (id > 0) != tc.fires {
				t.Fatalf("id=%d err=%v, want fires=%v", id, err, tc.fires)
			}
		})
	}
}

func TestTriggerPush_RespectsTriggerFilter(t *testing.T) {
	e, fs, fg := newEngineWithFakes(t)
	fs.seedRepo(1, "alice", "repo", "main")
	repo := &store.Repo{ID: 1, OwnerUsername: "alice", Name: "repo"}
	fg.addWorkflowsDir("alice", "repo", "sha", "pr.yml")
	fg.addBlob("alice", "repo", "sha", ".github/workflows/pr.yml", prOnlyWorkflow)

	pid, err := e.TriggerPush(context.Background(), repo, "refs/heads/main", "sha")
	if err != nil {
		t.Fatalf("TriggerPush: %v", err)
	}
	if pid != 0 {
		t.Errorf("PR-only workflow fired on push: pipelineID=%d", pid)
	}
	// And no pipeline / job records were created.
	if storeHasEvent(fs, "CreatePipeline:") {
		t.Errorf("pipeline created despite mismatched trigger: %v", fs.log)
	}
}

func TestTriggerPush_TagFiltersExcludeBranchesAndMatchNestedTags(t *testing.T) {
	const workflow = `name: Release
on:
  push:
    tags: ['release/**', '!release/archive/**']
jobs:
  publish:
    runs-on: ubuntu-latest
    steps: [{run: echo publish}]
`
	for ref, want := range map[string]bool{
		"refs/heads/main": false, "refs/tags/release/v1": true,
		"refs/heads/release/v1": false, "refs/tags/release/archive/v1": false, "refs/tags/v1": false,
	} {
		t.Run(ref, func(t *testing.T) {
			e, st, git := newEngineWithFakes(t)
			st.seedRepo(1, "alice", "project", "main")
			repo := &store.Repo{ID: 1, OwnerUsername: "alice", Name: "project"}
			git.addBlob(repo.OwnerUsername, repo.Name, "commit", ".forge/workflow.yaml", workflow)
			id, err := e.TriggerPush(t.Context(), repo, ref, "commit")
			if err != nil || (id > 0) != want {
				t.Fatalf("push pipeline = %d %v, want triggered = %v", id, err, want)
			}
		})
	}
}

// One bad workflow shouldn't sink the others (parse error in B doesn't
// prevent A from running). The trigger handler continues the loop.
const malformedYAML = `name: bad
on: push
this is not yaml: [
`

func TestTriggerPush_BadWorkflowIsSkippedNotFatal(t *testing.T) {
	e, fs, fg := newEngineWithFakes(t)
	fs.seedRepo(1, "alice", "repo", "main")
	repo := &store.Repo{ID: 1, OwnerUsername: "alice", Name: "repo"}
	fg.addWorkflowsDir("alice", "repo", "sha", "bad.yml", "good.yml")
	fg.addBlob("alice", "repo", "sha", ".github/workflows/bad.yml", malformedYAML)
	fg.addBlob("alice", "repo", "sha", ".github/workflows/good.yml", simpleWorkflow)

	pid, err := e.TriggerPush(context.Background(), repo, "refs/heads/main", "sha")
	if err != nil {
		t.Fatalf("TriggerPush: %v", err)
	}
	if pid == 0 {
		t.Fatal("good workflow should have fired even though bad.yml is malformed")
	}
}

// Matrix expansion: a 2x2 matrix produces 4 jobs.
const matrixWorkflow = `name: matrix
on: push
jobs:
  test:
    image: ${{ matrix.image }}
    strategy:
      matrix:
        os: [ubuntu, alpine]
        version: [1, 2]
    steps:
      - run: echo go-${{ matrix.version }}
`

func TestTriggerPush_MatrixExpandsIntoOneJobPerCombo(t *testing.T) {
	e, fs, fg := newEngineWithFakes(t)
	fs.seedRepo(1, "alice", "repo", "main")
	repo := &store.Repo{ID: 1, OwnerUsername: "alice", Name: "repo"}
	fg.addWorkflowsDir("alice", "repo", "sha", "matrix.yml")
	fg.addBlob("alice", "repo", "sha", ".github/workflows/matrix.yml", matrixWorkflow)

	if _, err := e.TriggerPush(context.Background(), repo, "refs/heads/main", "sha"); err != nil {
		t.Fatalf("TriggerPush: %v", err)
	}

	// Count CreateJobFull events.
	jobCount := 0
	for _, evt := range fs.log {
		if strings.HasPrefix(evt, "CreateJobFull:") {
			jobCount++
		}
	}
	// 2 (os) × 2 (version) = 4 jobs.
	if jobCount != 4 {
		t.Errorf("matrix job count: want 4, got %d (events: %v)", jobCount, fs.log)
	}
}

// Empty .github/workflows/ AND no .forge/workflow.yaml: TriggerPush
// must not crash and must not create a pipeline.
func TestTriggerPush_NoWorkflowsNoPipeline(t *testing.T) {
	e, fs, _ := newEngineWithFakes(t)
	fs.seedRepo(1, "alice", "norepo", "main")
	repo := &store.Repo{ID: 1, OwnerUsername: "alice", Name: "norepo"}
	// No blobs, no dirs seeded — every Blob() returns "not found".

	pid, err := e.TriggerPush(context.Background(), repo, "refs/heads/main", "sha")
	if err != nil {
		t.Fatalf("TriggerPush on no-workflow repo errored: %v", err)
	}
	if pid != 0 {
		t.Errorf("no-workflow repo created a pipeline: id=%d", pid)
	}
	if storeHasEvent(fs, "CreatePipeline:") {
		t.Error("pipeline created despite no workflows")
	}
}

// Branch extraction: ref="refs/heads/feature/x" should produce branch="feature/x".
func TestTriggerPush_BranchPrefixStripped(t *testing.T) {
	e, fs, fg := newEngineWithFakes(t)
	fs.seedRepo(1, "alice", "r", "main")
	repo := &store.Repo{ID: 1, OwnerUsername: "alice", Name: "r"}
	fg.addWorkflowsDir("alice", "r", "sha", "ci.yml")
	fg.addBlob("alice", "r", "sha", ".github/workflows/ci.yml", simpleWorkflow)

	_, err := e.TriggerPush(context.Background(), repo, "refs/heads/feature/x", "sha")
	if err != nil {
		t.Fatalf("TriggerPush: %v", err)
	}
	// Inspect the created pipeline's ref.
	for _, p := range fs.pipelines {
		if p.Ref != "feature/x" {
			t.Errorf("ref normalization: want 'feature/x', got %q", p.Ref)
		}
		return
	}
	t.Fatal("no pipeline was created")
}

// `.forge/workflow.yaml` legacy single-file path: must also be discovered.
func TestTriggerPush_LegacyForgePathDiscovered(t *testing.T) {
	e, fs, fg := newEngineWithFakes(t)
	fs.seedRepo(1, "alice", "r", "main")
	repo := &store.Repo{ID: 1, OwnerUsername: "alice", Name: "r"}
	// No .github/workflows/, but legacy .forge/workflow.yaml is present.
	fg.addBlob("alice", "r", "sha", ".forge/workflow.yaml", simpleWorkflow)

	pid, err := e.TriggerPush(context.Background(), repo, "refs/heads/main", "sha")
	if err != nil {
		t.Fatalf("TriggerPush: %v", err)
	}
	if pid == 0 {
		t.Error("legacy .forge/workflow.yaml didn't fire")
	}
}

// TriggerScheduled trigger string is "schedule"; workflows that only
// `on: push` must NOT fire when called as a schedule.
const scheduleWorkflow = `name: nightly
on: schedule
jobs:
  nightly:
    image: alpine
    steps:
      - run: echo nightly
`

func TestTriggerScheduled_FiltersToSchedule(t *testing.T) {
	e, fs, fg := newEngineWithFakes(t)
	fs.seedRepo(1, "alice", "r", "main")
	repo := &store.Repo{ID: 1, OwnerUsername: "alice", Name: "r"}
	fg.addWorkflowsDir("alice", "r", "sha", "push.yml", "nightly.yml")
	fg.addBlob("alice", "r", "sha", ".github/workflows/push.yml", simpleWorkflow)
	fg.addBlob("alice", "r", "sha", ".github/workflows/nightly.yml", scheduleWorkflow)

	if _, err := e.TriggerScheduled(context.Background(), repo, "refs/heads/main", "sha"); err != nil {
		t.Fatalf("TriggerScheduled: %v", err)
	}
	// Only the nightly job should have been created.
	pushFired := false
	nightlyFired := false
	for _, evt := range fs.log {
		if strings.HasPrefix(evt, "CreateJobFull:build") {
			pushFired = true
		}
		if strings.HasPrefix(evt, "CreateJobFull:nightly") {
			nightlyFired = true
		}
	}
	if pushFired {
		t.Error("push-trigger workflow fired on schedule trigger")
	}
	if !nightlyFired {
		t.Error("schedule-trigger workflow didn't fire on schedule trigger")
	}
}

// Retry: creates a new pipeline at the same commit, references original repo.
func TestRetry_CreatesNewPipeline(t *testing.T) {
	e, fs, fg := newEngineWithFakes(t)
	fs.seedRepo(1, "alice", "r", "main")
	repo := &store.Repo{ID: 1, OwnerUsername: "alice", Name: "r"}
	fg.addWorkflowsDir("alice", "r", "sha1", "ci.yml")
	fg.addBlob("alice", "r", "sha1", ".github/workflows/ci.yml", simpleWorkflow)

	originalPID, err := e.TriggerPush(context.Background(), repo, "refs/heads/main", "sha1")
	if err != nil || originalPID == 0 {
		t.Fatalf("seed: %v pid=%d", err, originalPID)
	}

	retryPID, err := e.Retry(context.Background(), originalPID)
	if err != nil {
		t.Fatalf("Retry: %v", err)
	}
	if retryPID == 0 {
		t.Fatal("Retry returned 0")
	}
	if retryPID == originalPID {
		t.Errorf("Retry should produce a NEW pipeline, got same id %d", retryPID)
	}
	// Two pipelines should exist now, both for the same commit.
	count := 0
	for _, p := range fs.pipelines {
		if p.CommitSHA == "sha1" {
			count++
		}
	}
	if count != 2 {
		t.Errorf("after retry: want 2 pipelines for sha1, got %d", count)
	}
}

// Retry on a nonexistent pipeline should return an error, not crash.
func TestRetry_NonExistentPipeline(t *testing.T) {
	e, _, _ := newEngineWithFakes(t)
	_, err := e.Retry(context.Background(), 99999)
	if err == nil {
		t.Error("Retry of nonexistent pipeline returned nil error")
	}
}
