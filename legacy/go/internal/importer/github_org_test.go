package importer

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strconv"
	"strings"
	"testing"
)

// We mock the GitHub REST surface in a httptest server. Pagination is the
// thing most likely to silently miss repos in real-world bulk imports — a
// 17-repo org returns one page; a 200-repo org returns 2 pages and a buggy
// client stops at 100. Tests exercise both.

func newMockGH(t *testing.T, total int, requireToken bool) *httptest.Server {
	t.Helper()
	mux := http.NewServeMux()

	orgHandler := func(w http.ResponseWriter, r *http.Request) {
		if requireToken {
			if r.Header.Get("Authorization") != "Bearer secret" {
				w.WriteHeader(http.StatusUnauthorized)
				_, _ = w.Write([]byte(`{"message":"bad creds"}`))
				return
			}
		}
		q := r.URL.Query()
		page, _ := strconv.Atoi(q.Get("page"))
		if page < 1 {
			page = 1
		}
		const perPage = 100
		start := (page - 1) * perPage
		if start >= total {
			_ = json.NewEncoder(w).Encode([]GHRepo{})
			return
		}
		end := start + perPage
		if end > total {
			end = total
		}
		batch := make([]GHRepo, 0, end-start)
		for i := start; i < end; i++ {
			batch = append(batch, GHRepo{
				Name:       fmt.Sprintf("repo-%03d", i),
				FullName:   fmt.Sprintf("acme/repo-%03d", i),
				Private:    i%5 == 0,           // every 5th private
				Fork:       i%7 == 0 && i != 0, // every 7th a fork
				Archived:   i == 3,
				CloneURL:   fmt.Sprintf("https://github.com/acme/repo-%03d.git", i),
				DefaultRef: "main",
			})
		}
		_ = json.NewEncoder(w).Encode(batch)
	}

	mux.HandleFunc("/orgs/acme/repos", orgHandler)
	mux.HandleFunc("/orgs/missing/repos", func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusNotFound)
		_, _ = w.Write([]byte(`{"message":"Not Found"}`))
	})
	mux.HandleFunc("/users/missing/repos", orgHandler) // fallback path
	mux.HandleFunc("/orgs/ratelimited/repos", func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusForbidden)
		_, _ = w.Write([]byte(`{"message":"API rate limit exceeded for 1.2.3.4"}`))
	})

	srv := httptest.NewServer(mux)
	return srv
}

func TestGHLister_SinglePage(t *testing.T) {
	srv := newMockGH(t, 17, false)
	defer srv.Close()
	l := &GHLister{HTTP: srv.Client(), Endpoint: srv.URL}

	repos, err := l.ListOrgRepos(context.Background(), "acme", "")
	if err != nil {
		t.Fatalf("ListOrgRepos: %v", err)
	}
	if len(repos) != 17 {
		t.Errorf("expected 17 repos, got %d", len(repos))
	}
}

func TestGHLister_Paginates(t *testing.T) {
	// 250 repos = 3 pages (100, 100, 50). A naive client stops at 100.
	srv := newMockGH(t, 250, false)
	defer srv.Close()
	l := &GHLister{HTTP: srv.Client(), Endpoint: srv.URL}

	repos, err := l.ListOrgRepos(context.Background(), "acme", "")
	if err != nil {
		t.Fatalf("ListOrgRepos: %v", err)
	}
	if len(repos) != 250 {
		t.Errorf("expected 250 repos across 3 pages, got %d", len(repos))
	}
	// Names are unique → no duplicate pages.
	seen := map[string]bool{}
	for _, r := range repos {
		if seen[r.Name] {
			t.Errorf("duplicate repo %s — pagination is double-counting", r.Name)
		}
		seen[r.Name] = true
	}
}

func TestGHLister_AuthForwardsBearer(t *testing.T) {
	srv := newMockGH(t, 5, true)
	defer srv.Close()
	l := &GHLister{HTTP: srv.Client(), Endpoint: srv.URL}

	// Without token → 401.
	if _, err := l.ListOrgRepos(context.Background(), "acme", ""); err == nil {
		t.Error("expected error without token")
	}
	// With token → success.
	if _, err := l.ListOrgRepos(context.Background(), "acme", "secret"); err != nil {
		t.Errorf("with token: %v", err)
	}
}

func TestGHLister_FallsBackToUserOn404(t *testing.T) {
	srv := newMockGH(t, 3, false)
	defer srv.Close()
	l := &GHLister{HTTP: srv.Client(), Endpoint: srv.URL}

	// `missing` org doesn't exist; the lister should fall back to
	// /users/missing/repos which does. (Real-world ergonomic: people type
	// their own GH username thinking it's an org.)
	repos, err := l.ListOrgRepos(context.Background(), "missing", "")
	if err != nil {
		t.Fatalf("expected fallback to /users/, got error: %v", err)
	}
	if len(repos) != 3 {
		t.Errorf("fallback got %d repos, want 3", len(repos))
	}
}

func TestGHLister_RateLimitErrorIsClear(t *testing.T) {
	srv := newMockGH(t, 5, false)
	defer srv.Close()
	l := &GHLister{HTTP: srv.Client(), Endpoint: srv.URL}
	_, err := l.ListOrgRepos(context.Background(), "ratelimited", "")
	if err == nil {
		t.Fatal("expected rate-limit error")
	}
	if !strings.Contains(err.Error(), "rate") {
		t.Errorf("error message should mention rate limit, got: %v", err)
	}
}
