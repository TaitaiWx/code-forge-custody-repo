// Package importer brings external repos into forged. The MVP supports any
// HTTPS git URL: clone bare → place under data/repos/<owner>/<name>.git →
// install pre-receive hook. Issues / PRs / stars are NOT migrated yet (would
// require provider-specific API plumbing); just the git history.
package importer

import (
	"context"
	"errors"
	"fmt"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
)

type Result struct {
	OnDiskPath  string
	BranchCount int
	HEAD        string
}

// CloneAny clones any HTTPS git URL into the destination bare repo path.
// `authToken` if non-empty is injected as Basic auth (`x-access-token:<token>` for GH).
// Returns Result with on-disk path + basic stats.
func CloneAny(ctx context.Context, sourceURL, destBarePath, authToken string) (*Result, error) {
	if !strings.HasPrefix(sourceURL, "https://") && !strings.HasPrefix(sourceURL, "http://") {
		return nil, errors.New("only http(s) URLs supported")
	}
	finalURL := sourceURL
	if authToken != "" {
		u, err := url.Parse(sourceURL)
		if err != nil {
			return nil, err
		}
		// GitHub-style PAT: username "x-access-token", password = token.
		u.User = url.UserPassword("x-access-token", authToken)
		finalURL = u.String()
	}
	if err := os.MkdirAll(filepath.Dir(destBarePath), 0o755); err != nil {
		return nil, err
	}
	// Reserve the directory exclusively. On failure this clone may only clean
	// up its own partial directory, never a different repository at this slug.
	if err := os.Mkdir(destBarePath, 0o700); err != nil {
		return nil, err
	}
	cmd := exec.CommandContext(ctx, "git", "clone", "--bare", "--quiet", finalURL, destBarePath)
	if out, err := cmd.CombinedOutput(); err != nil {
		_ = os.RemoveAll(destBarePath)
		// Don't leak the auth token in error output.
		safe := string(out)
		if authToken != "" {
			safe = strings.ReplaceAll(safe, authToken, "***")
		}
		return nil, fmt.Errorf("git clone: %w (%s)", err, safe)
	}
	r := &Result{OnDiskPath: destBarePath}
	// Count branches.
	out, _ := exec.CommandContext(ctx, "git", "--git-dir="+destBarePath, "for-each-ref", "--format=%(refname:short)", "refs/heads/").Output()
	for _, line := range strings.Split(strings.TrimSpace(string(out)), "\n") {
		if line != "" {
			r.BranchCount++
		}
	}
	out, _ = exec.CommandContext(ctx, "git", "--git-dir="+destBarePath, "symbolic-ref", "HEAD").Output()
	r.HEAD = strings.TrimSpace(strings.TrimPrefix(string(out), "ref: "))
	return r, nil
}

// SuggestNameFromURL extracts the repo name from a clone URL: my-cool-repo.git → my-cool-repo.
func SuggestNameFromURL(sourceURL string) string {
	u, err := url.Parse(sourceURL)
	if err != nil {
		return ""
	}
	base := filepath.Base(u.Path)
	base = strings.TrimSuffix(base, ".git")
	return base
}
