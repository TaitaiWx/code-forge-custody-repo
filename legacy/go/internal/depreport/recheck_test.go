package depreport

import (
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
)

func TestParseOSVPreservesCleanInventory(t *testing.T) {
	report, err := ParseOSV([]byte(`{"results":[
	  {"source":{"path":"/private/workspace/lockfile"},"packages":[{"package":{"name":"fixture","version":"1.2.0","ecosystem":"npm"}}]},
	  {"source":{"path":"./package-lock.json"},"packages":[
	    {"package":{"name":"fixture","version":"1.2.0","ecosystem":"npm","commit":"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"}},
	    {"package":{"name":"https://example.test/git-fixture","ecosystem":"GIT","version":"v2","commit":"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"}}
	  ]}
	]}`))
	if err != nil || report.PackageCount != 2 || report.FindingCount != 0 || len(report.Inventory) != 2 {
		t.Fatalf("parse report = %+v %v", report, err)
	}
	for _, pkg := range report.Inventory {
		switch pkg.Name {
		case "fixture":
			if pkg.Source != "package-lock.json" || pkg.Ecosystem != "npm" || pkg.Version != "1.2.0" || pkg.Commit != "" {
				t.Fatalf("normalized package = %+v", pkg)
			}
		case "https://example.test/git-fixture":
			if pkg.Source != "package-lock.json" || pkg.Ecosystem != "Git" || pkg.Version != "v2" || len(pkg.Commit) != 40 {
				t.Fatalf("normalized commit = %+v", pkg)
			}
		default:
			t.Fatalf("unexpected package = %+v", pkg)
		}
	}
}

func TestOSVRecheckFollowsPerQueryPagination(t *testing.T) {
	calls := make(chan []byte, 4)
	mirror := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, err := io.ReadAll(r.Body)
		if err != nil || r.Method != http.MethodPost || r.URL.Path != "/v1/querybatch" {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		calls <- body
		if strings.Contains(string(body), `"page_token":"fixture-page"`) {
			fmt.Fprint(w, `{"results":[{"vulns":[{"id":"TEST-002"},{"id":"TEST-001"}]}]}`)
			return
		}
		fmt.Fprint(w, `{"results":[{"vulns":[{"id":"TEST-001","modified":"2026-12-05T00:00:00Z"}],"next_page_token":"fixture-page"},{}]}`)
	}))
	t.Cleanup(mirror.Close)
	checker, err := NewOSVClient(mirror.URL + "/v1/querybatch")
	if err != nil {
		t.Fatal(err)
	}
	commit := strings.Repeat("e", 40)
	result, err := checker.Recheck(t.Context(), []Package{
		{Name: "fixture", Ecosystem: "npm", Version: "1.2.0", Source: "private-lock.json"},
		{Name: "https://example.test/git-fixture", Ecosystem: "Git", Version: "v2", Commit: commit},
	})
	if err != nil || result.FindingCount != 2 || len(result.Findings) != 2 || result.Findings[1].ID != "TEST-002" ||
		result.Findings[0].Source != "private-lock.json" {
		t.Fatalf("OSV rescan = %+v %v", result, err)
	}
	if len(calls) != 2 {
		t.Fatalf("got %d requests, want 2", len(calls))
	}
	first, second := <-calls, <-calls
	for _, request := range [][]byte{first, second} {
		if strings.Contains(string(request), "private-lock") || strings.Contains(string(request), "git-fixture") {
			t.Fatalf("OSV request shared repo paths or an unnecessary Git name: %s", request)
		}
	}
	var raw struct {
		Queries []map[string]json.RawMessage `json:"queries"`
	}
	if err := json.Unmarshal(first, &raw); err != nil || len(raw.Queries) != 2 || len(raw.Queries[1]) != 1 ||
		string(raw.Queries[1]["commit"]) != fmt.Sprintf("%q", commit) {
		t.Fatalf("commit query shape = %s", first)
	}
	if err := json.Unmarshal(second, &raw); err != nil || len(raw.Queries) != 1 {
		t.Fatalf("page request repeated completed lookups: %s", second)
	}
}

func TestOSVRecheckNeverAcceptsIncompleteResponses(t *testing.T) {
	for _, body := range []string{
		`{"results":[]}`,
		`{"results":[null]}`,
		`{"results":[{"error":"unavailable"}]}`,
		`{"results":[{"status":"unavailable"}]}`,
		`{"results":[{"vulns":[{"id":"TEST-001"}],"next_token":"missing-page"}]}`,
		`{"results":[{"vulns":[{"id":"unsafe/path"}]}]}`,
		`{"results":[{"next_page_token":"repeating"}]}`,
		`{"results":[{}]}{}`,
	} {
		t.Run(body, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				fmt.Fprint(w, body)
			}))
			t.Cleanup(server.Close)
			checker, err := NewOSVClient(server.URL + "/v1/querybatch")
			if err != nil {
				t.Fatal(err)
			}
			if _, err := checker.Recheck(t.Context(), []Package{{Name: "fixture", Ecosystem: "npm", Version: "1.0"}}); err == nil {
				t.Fatal("accepted an incomplete response as clean")
			}
		})
	}
}

func TestOSVRecheckDoesNotFollowCrossHostRedirects(t *testing.T) {
	var followed atomic.Bool
	destination := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		followed.Store(true)
		fmt.Fprint(w, `{"results":[{}]}`)
	}))
	t.Cleanup(destination.Close)
	redirect := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Redirect(w, r, destination.URL, http.StatusTemporaryRedirect)
	}))
	t.Cleanup(redirect.Close)
	checker, err := NewOSVClient(redirect.URL + "/v1/querybatch")
	if err != nil {
		t.Fatal(err)
	}
	_, err = checker.Recheck(t.Context(), []Package{{Name: "fixture", Ecosystem: "npm", Version: "1.0.0"}})
	if err == nil || followed.Load() {
		t.Fatal("OSV client followed a redirect away from its configured endpoint")
	}
}
