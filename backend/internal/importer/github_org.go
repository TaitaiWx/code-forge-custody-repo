package importer

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"strings"
	"time"
)

// GitHub API client for org / user repo enumeration. Intentionally a thin
// shim — we don't want a full SDK dep (60+ MB of transitive go-github code)
// for the one thing we need: list the repos.
//
// Uses the public REST API at https://api.github.com unless overridden via
// GHEndpoint (for GitHub Enterprise users).

type GHRepo struct {
	Name        string `json:"name"`
	FullName    string `json:"full_name"`    // "owner/name"
	Description string `json:"description"`
	Private     bool   `json:"private"`
	Fork        bool   `json:"fork"`
	Archived    bool   `json:"archived"`
	HTMLURL     string `json:"html_url"`
	CloneURL    string `json:"clone_url"`
	DefaultRef  string `json:"default_branch"`
	UpdatedAt   string `json:"updated_at"`
	Size        int    `json:"size"` // in KB
}

type GHLister struct {
	HTTP     *http.Client
	Endpoint string // default https://api.github.com
}

func NewGHLister() *GHLister {
	return &GHLister{
		HTTP:     &http.Client{Timeout: 30 * time.Second},
		Endpoint: "https://api.github.com",
	}
}

// ListOrgRepos paginates through every repo in the org. Token is optional; an
// unauthenticated call sees only public repos. The /users/{name}/repos path
// is tried as a fallback when /orgs/{name} 404s — many people pass their
// personal account by mistake and we want that to "just work".
//
// Returns the FULL list (no streaming); a typical org has dozens to low
// thousands of repos, which fits in memory and is faster than streaming a
// generator across goroutines.
func (l *GHLister) ListOrgRepos(ctx context.Context, org, token string) ([]GHRepo, error) {
	out, err := l.listRepos(ctx, "/orgs/"+org+"/repos", token)
	if err == nil {
		return out, nil
	}
	// Fall back to user repos. We only do this on 404; other errors propagate.
	if !isHTTP404(err) {
		return nil, err
	}
	return l.listRepos(ctx, "/users/"+org+"/repos", token)
}

// ListUserRepos is a direct call to /users/{user}/repos. Use when you know
// the target is a personal account (no fallback chain).
func (l *GHLister) ListUserRepos(ctx context.Context, user, token string) ([]GHRepo, error) {
	return l.listRepos(ctx, "/users/"+user+"/repos", token)
}

func (l *GHLister) listRepos(ctx context.Context, path, token string) ([]GHRepo, error) {
	var all []GHRepo
	page := 1
	for {
		// per_page=100 is the GitHub API max. Anything more and the API
		// silently caps anyway.
		url := fmt.Sprintf("%s%s?per_page=100&page=%d&type=all&sort=updated", l.Endpoint, path, page)
		req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
		if err != nil {
			return nil, err
		}
		req.Header.Set("Accept", "application/vnd.github+json")
		req.Header.Set("X-GitHub-Api-Version", "2022-11-28")
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		resp, err := l.HTTP.Do(req)
		if err != nil {
			return nil, fmt.Errorf("github GET %s: %w", path, err)
		}
		// Handle status BEFORE reading body so we can return a typed 404.
		if resp.StatusCode == http.StatusNotFound {
			resp.Body.Close()
			return nil, &httpError{Status: 404, Path: path}
		}
		if resp.StatusCode == http.StatusForbidden {
			body, _ := io.ReadAll(io.LimitReader(resp.Body, 4096))
			resp.Body.Close()
			// Rate limited? GitHub uses 403 with a specific body when so.
			if strings.Contains(string(body), "rate limit") {
				return nil, fmt.Errorf("github rate-limited (pass a token to raise the limit): %s", strings.TrimSpace(string(body)))
			}
			return nil, fmt.Errorf("github 403 on %s: %s", path, strings.TrimSpace(string(body)))
		}
		if resp.StatusCode >= 300 {
			body, _ := io.ReadAll(io.LimitReader(resp.Body, 4096))
			resp.Body.Close()
			return nil, fmt.Errorf("github %d on %s: %s", resp.StatusCode, path, strings.TrimSpace(string(body)))
		}

		var batch []GHRepo
		if err := json.NewDecoder(resp.Body).Decode(&batch); err != nil {
			resp.Body.Close()
			return nil, fmt.Errorf("decode response: %w", err)
		}
		resp.Body.Close()
		all = append(all, batch...)
		// Last page when fewer than 100 results.
		if len(batch) < 100 {
			break
		}
		page++
		// Guard against runaway pagination (impossibly large orgs).
		if page > 100 {
			return nil, fmt.Errorf("github org has > 10000 repos; refusing to paginate further")
		}
	}
	return all, nil
}

type httpError struct {
	Status int
	Path   string
}

func (e *httpError) Error() string { return fmt.Sprintf("github %d on %s", e.Status, e.Path) }

func isHTTP404(err error) bool {
	if err == nil {
		return false
	}
	if he, ok := err.(*httpError); ok {
		return he.Status == 404
	}
	return false
}
