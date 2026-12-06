package argocd

import (
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestObserveUsesConfiguredApplication(t *testing.T) {
	t.Parallel()
	const applied = "9cd3f93e7519c720a9833ed842c941b0329c3dca"
	binding := Binding{RepositoryID: 12, Repository: "team/app", Environment: "prod", Project: "team", Namespace: "argocd", Application: "app-prod"}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodGet || r.URL.Path != "/api/v1/applications/app-prod" ||
			r.URL.Query().Get("appNamespace") != "argocd" || r.URL.Query().Get("project") != "team" ||
			r.Header.Get("Authorization") != "Bearer test-token" {
			t.Errorf("incorrect Application API request: %s %s", r.Method, r.URL)
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		fmt.Fprintf(w, `{"metadata":{"name":"app-prod","namespace":"argocd"},
			"spec":{"project":"team","source":{"repoURL":"https://git.example.test/team/manifests.git","path":"apps/demo"}},
			"status":{"sync":{"status":"Synced","revision":"a930f17c9319c6904ab8c62193a21a03b6e06333"},"health":{"status":"Healthy"},
			"history":[{"id":2,"revision":%q,"deployedAt":"2026-01-02T11:10:00Z","source":{"repoURL":"https://git.example.test/team/manifests.git","path":"apps/demo"}},
			{"id":1,"revision":"f33f67af41b9b361ea93fefed346d4c2a01ca201","deployedAt":"2026-01-01T11:10:00Z","source":{"repoURL":"https://git.example.test/team/manifests.git","path":"apps/demo"}}]}}`, applied)
	}))
	defer server.Close()
	p, err := New(server.URL, "test-token", []Binding{binding})
	if err != nil {
		t.Fatal(err)
	}
	got, err := p.Observe(t.Context(), binding)
	if err != nil || got.Sync != "Synced" || got.Health != "Healthy" || got.Revision != applied {
		t.Fatalf("observation = %+v, %v", got, err)
	}
	if _, ok := p.Binding(13, "team", "app", "prod"); ok {
		t.Fatal("unexpected binding for another repository")
	}
}

func TestObserveDoesNotTreatComparisonOrAnOldSourceAsApplied(t *testing.T) {
	t.Parallel()
	const compared = "9cd3f93e7519c720a9833ed842c941b0329c3dca"
	binding := Binding{RepositoryID: 12, Repository: "team/app", Environment: "prod", Project: "team", Namespace: "argocd", Application: "app-prod"}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		fmt.Fprintf(w, `{"metadata":{"name":"app-prod","namespace":"argocd"},
			"spec":{"project":"team","source":{"repoURL":"https://git.example.test/team/manifests.git","path":"apps/current"}},
			"status":{"sync":{"status":"Synced","revision":%q},"health":{"status":"Healthy"},
			"history":[{"id":1,"revision":%q,"deployedAt":"2026-01-02T11:10:00Z","source":{"repoURL":"https://git.example.test/team/manifests.git","path":"apps/old"}}]}}`, compared, compared)
	}))
	defer server.Close()
	p, err := New(server.URL, "test-token", []Binding{binding})
	if err != nil {
		t.Fatal(err)
	}
	got, err := p.Observe(t.Context(), binding)
	if err != nil || got.Revision != "" {
		t.Fatalf("expected no confirmed applied revision, got %+v, %v", got, err)
	}
}

func TestBindingSupportsNestedRepositoryNamespaces(t *testing.T) {
	binding := Binding{RepositoryID: 12, Repository: "Team/Platform/App", Environment: "prod", Project: "team",
		Namespace: "argocd", Application: "app-prod"}
	p, err := New("https://argo.example.test", "test-token", []Binding{binding})
	if err != nil {
		t.Fatal(err)
	}
	if got, ok := p.Binding(12, "team/platform", "app", "prod"); !ok || got.Repository != "team/platform/app" {
		t.Fatalf("nested binding = %+v, found %v", got, ok)
	}
}

func TestApprovedSyncSendsPinnedRevision(t *testing.T) {
	t.Parallel()
	const revision = "9cd3f93e7519c720a9833ed842c941b0329c3dca"
	binding := Binding{RepositoryID: 12, Repository: "team/app", Environment: "prod", Project: "team",
		Namespace: "argocd", Application: "app-prod", AllowSync: true}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/api/v1/applications/app-prod/sync" {
			t.Errorf("unexpected sync request %s %s", r.Method, r.URL)
		}
		var body struct {
			Revision  string `json:"revision"`
			Project   string `json:"project"`
			Namespace string `json:"appNamespace"`
			Prune     *bool  `json:"prune"`
		}
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			t.Errorf("sync request JSON: %v", err)
		}
		if body.Revision != revision || body.Project != "team" || body.Namespace != "argocd" || body.Prune == nil || *body.Prune {
			t.Errorf("unexpected sync body %+v", body)
		}
		w.WriteHeader(http.StatusOK)
	}))
	defer server.Close()
	p, err := New(server.URL, "test-token", []Binding{binding})
	if err != nil {
		t.Fatal(err)
	}
	if err := p.Sync(t.Context(), binding, revision); err != nil {
		t.Fatal(err)
	}
}
