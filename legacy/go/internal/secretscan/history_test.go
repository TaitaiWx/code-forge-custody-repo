package secretscan

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func TestHistoryResumesBeyondPushObjectLimit(t *testing.T) {
	repo := t.TempDir()
	git := func(input string, args ...string) string {
		t.Helper()
		cmd := exec.CommandContext(t.Context(), "git", append([]string{"-C", repo}, args...)...)
		cmd.Stdin = strings.NewReader(input)
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("git %v: %v %s", args, err, out)
		}
		return strings.TrimSpace(string(out))
	}
	git("", "init", "--bare", "--quiet")
	var input strings.Builder
	input.WriteString("commit refs/heads/main\ncommitter Fixture <fixture@example.test> 1000000000 +0000\ndata 7\nfixture\n")
	marker := "-----BEGIN OPENSSH " + "PRIVATE KEY-----\n" + strings.Repeat("X", 48) + "\n"
	for i := range maxObjects + 5 {
		content := fmt.Sprintf("ordinary fixture %06d\n", i)
		if i >= maxObjects-25 {
			content += marker
		}
		fmt.Fprintf(&input, "M 100644 inline file-%06d\ndata %d\n%s\n", i, len(content), content)
	}
	input.WriteString("\ndone\n")
	git(input.String(), "fast-import", "--quiet")
	tip := git("", "rev-parse", "refs/heads/main")
	git("", "update-ref", "refs/tags/snapshot-tag", tip)

	const generation = 1
	snapshot, err := PrepareHistory(t.Context(), repo, generation)
	total := snapshot.Total
	if err != nil || total <= maxObjects || snapshot.Shallow {
		t.Fatalf("snapshot = %+v, %v", snapshot, err)
	}
	first, err := ScanHistoryBatch(t.Context(), repo, generation, 0)
	if err != nil || first.Checked == 0 || first.Checked >= total {
		t.Fatalf("first batch = %+v, %v", first, err)
	}
	git("", "update-ref", "-d", "refs/heads/main")
	git("", "update-ref", "-d", "refs/tags/snapshot-tag")
	git("", "prune", "--expire=now")
	if got := git("", "rev-parse", "refs/forged/secret-history/"+tip); got != tip {
		t.Fatalf("snapshot reference = %s, want %s", got, tip)
	}
	if resumed, err := PrepareHistory(t.Context(), repo, generation); err != nil || resumed != snapshot {
		t.Fatalf("reopen snapshot after ref change = %+v, %v", resumed, err)
	}
	seen := map[string]bool{}
	record := func(findings []Finding) {
		for _, match := range findings {
			if match.Rule != "private-key" || !ObjectID(match.Object) || seen[match.Object] {
				t.Fatalf("invalid or repeated finding: %+v", match)
			}
			seen[match.Object] = true
		}
	}
	record(first.Findings)
	for checked := first.Checked; checked < total; {
		next, err := ScanHistoryBatch(t.Context(), repo, generation, checked)
		if err != nil || next.Total != total || next.Checked <= checked || next.Skipped != 0 {
			t.Fatalf("resume at %d = %+v, %v", checked, next, err)
		}
		record(next.Findings)
		checked = next.Checked
	}
	if len(seen) != 30 {
		t.Fatalf("found %d matching objects, want 30", len(seen))
	}
	if err := ClearHistory(t.Context(), repo); err != nil {
		t.Fatal(err)
	}
	if output := git("", "for-each-ref", "--format=%(refname)", "refs/forged/secret-history/"); output != "" {
		t.Fatalf("snapshot refs remained after cleanup: %s", output)
	}
	if _, err := os.Stat(historyManifestPath(repo, generation)); !os.IsNotExist(err) {
		t.Fatalf("manifest remains after cleanup: %v", err)
	}
}

func TestHistoryCannotCompleteWithUnreadableRefs(t *testing.T) {
	repo := t.TempDir()
	cmd := exec.CommandContext(t.Context(), "git", "-C", repo, "init", "--bare", "--quiet")
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("git init: %v %s", err, out)
	}
	const refName = "damaged-fixture-ref"
	if err := os.WriteFile(filepath.Join(repo, "refs", "heads", refName), []byte("damaged data\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := PrepareHistory(t.Context(), repo, 1); err == nil || strings.Contains(err.Error(), refName) {
		t.Fatalf("malformed reference did not return a sanitized error: %v", err)
	}
}
