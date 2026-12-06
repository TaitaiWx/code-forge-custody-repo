package http

import (
	"encoding/json"
	"fmt"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"testing"

	repoapi "github.com/fengwenxuan/forged/internal/http/repo"
	"github.com/fengwenxuan/forged/internal/secretscan"
	"github.com/fengwenxuan/forged/internal/store"
)

func TestSecretHistoryCheckpointsAndPagesFindings(t *testing.T) {
	h := newTestHarnessWithDSN(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	ctx := t.Context()
	const owner, writer, name, password = "history-owner", "history-writer", "history-scan", "fixture-password"
	const api = "/api/repos/" + owner + "/" + name + "/secret-protection/scan"
	h.createUser(owner, password, false)
	writerID := h.createUser(writer, password, false)
	admin := h.loginAs(owner, password)
	collaborator := h.loginAs(writer, password)
	request := func(method, path string, actor *session, data any, want int) []byte {
		t.Helper()
		status, body := h.req(method, path, actor, data)
		if status != want {
			t.Fatalf("%s %s = %d, want %d: %s", method, path, status, want, body)
		}
		return body
	}
	request(http.MethodPost, "/api/repos", admin, map[string]any{"name": name, "is_private": false}, http.StatusCreated)
	project, err := h.store.GetRepo(ctx, owner, name)
	if err != nil {
		t.Fatal(err)
	}
	if err := h.store.AddCollaborator(ctx, project.ID, writerID, "write"); err != nil {
		t.Fatal(err)
	}
	request(http.MethodGet, api, nil, nil, http.StatusUnauthorized)
	request(http.MethodGet, api, collaborator, nil, http.StatusForbidden)
	request(http.MethodPost, api+"?background=1", collaborator, nil, http.StatusForbidden)
	if got := strings.TrimSpace(string(request(http.MethodGet, api, admin, nil, http.StatusOK))); got != "null" {
		t.Fatalf("unrequested history scan = %s", got)
	}

	marker := "-----BEGIN OPENSSH " + "PRIVATE KEY-----"
	value := strings.Repeat("X", 48)
	var input strings.Builder
	input.WriteString("commit refs/heads/main\ncommitter Fixture <fixture@example.test> 1000000000 +0000\ndata 7\nfixture\n")
	for i := range 1030 {
		content := fmt.Sprintf("synthetic %d\n", i)
		if i < 55 {
			content += marker + "\n" + value + "\n"
		}
		fmt.Fprintf(&input, "M 100644 inline file-%04d\ndata %d\n%s\n", i, len(content), content)
	}
	oversized := strings.Repeat("X", (16<<20)+1)
	fmt.Fprintf(&input, "M 100644 inline oversize\ndata %d\n%s\n\ndone\n", len(oversized), oversized)
	path := h.h.Git.Path(owner, name)
	cmd := exec.CommandContext(ctx, "git", "--git-dir", path, "fast-import", "--quiet")
	cmd.Stdin = strings.NewReader(input.String())
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("prepare Git fixture: %v %s", err, out)
	}

	type page struct {
		store.SecretHistoryScan
		Findings  []secretscan.Finding `json:"findings"`
		NextAfter string               `json:"next_after"`
		Complete  bool                 `json:"complete"`
	}
	read := func(method, uri string, status int) page {
		t.Helper()
		raw := request(method, uri, admin, nil, status)
		if strings.Contains(string(raw), marker) || strings.Contains(string(raw), value) {
			t.Fatal("historical scan disclosed a fixture value")
		}
		var result page
		if err := json.Unmarshal(raw, &result); err != nil {
			t.Fatalf("invalid report: %v", err)
		}
		return result
	}
	start := read(http.MethodPost, api+"?background=1", 202)
	if start.Generation != 1 || start.Status != "queued" {
		t.Fatalf("new report: %+v", start.SecretHistoryScan)
	}
	retry := read(http.MethodPost, api+"?background=1", 202)
	if retry.Generation != start.Generation {
		t.Fatalf("duplicate request queued generation %d", retry.Generation)
	}

	oldWorker := repoapi.New(h.h.Server)
	for range 2 {
		if err := oldWorker.ProcessSecretHistory(ctx); err != nil {
			t.Fatal(err)
		}
	}
	mid := read(http.MethodGet, api, 200)
	if mid.Status != "running" || mid.Checked == 0 || mid.Checked >= mid.TotalObjects {
		t.Fatalf("checkpoint was not observable: %+v", mid.SecretHistoryScan)
	}
	newWorker := repoapi.New(h.h.Server)
	for range 3 {
		if err := newWorker.ProcessSecretHistory(ctx); err != nil {
			t.Fatal(err)
		}
	}
	end := read(http.MethodGet, api, 200)
	if end.Complete || end.Status != "partial" || end.Skipped != 1 || end.Checked != end.TotalObjects ||
		end.FindingCount != 55 || len(end.Findings) != 50 || end.NextAfter == "" {
		t.Fatalf("unexpected report: %+v, visible findings %d", end.SecretHistoryScan, len(end.Findings))
	}
	if flags, err := h.store.GetSecretHistory(ctx, project.ID); err != nil || flags.Cleanup {
		t.Fatalf("terminal scan left cleanup pending: %v", err)
	}
	pageURI := api + "?generation=" + strconv.FormatInt(end.Generation, 10) + "&after=" + end.NextAfter
	last := read(http.MethodGet, pageURI, 200)
	if len(last.Findings) != 5 || last.NextAfter != "" || last.Findings[0].Object <= end.NextAfter {
		t.Fatal("finding pagination did not return the remaining five matches")
	}
	if next := read(http.MethodPost, api+"?background=1", 202); next.Generation != 2 || len(next.Findings) != 0 {
		t.Fatalf("new generation reused findings: %+v", next.SecretHistoryScan)
	}
	request(http.MethodGet, pageURI, admin, nil, 409)
	tip, err := exec.CommandContext(ctx, "git", "--git-dir", path, "rev-parse", "refs/heads/main").Output()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(path, "shallow"), tip, 0o600); err != nil {
		t.Fatal(err)
	}
	for range 3 {
		if err := newWorker.ProcessSecretHistory(ctx); err != nil {
			t.Fatal(err)
		}
	}
	shallow := read(http.MethodGet, api, 200)
	if shallow.Generation != 2 || shallow.Status != "partial" || shallow.Complete ||
		shallow.Reason != "shallow_history" || shallow.Checked != shallow.TotalObjects || shallow.FindingCount != 55 {
		t.Fatalf("shallow history incorrectly reported coverage: %+v", shallow.SecretHistoryScan)
	}
}
