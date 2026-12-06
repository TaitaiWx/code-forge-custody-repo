package http

import (
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strconv"
	"sync/atomic"
	"testing"

	"github.com/fengwenxuan/forged/internal/argocd"
	"github.com/fengwenxuan/forged/internal/store"
)

func TestArgoDeliveryRequiresApprovalAndKeepsCIState(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	var repo store.Repo
	th.reqJSON("POST", "/api/repos", sess, map[string]any{"name": "delivery", "is_private": true}, &repo)
	if repo.ID <= 0 {
		t.Fatal("fixture repository was not created")
	}
	const expectedRevision = "9cd3f93e7519c720a9833ed842c941b0329c3dca"
	var syncCount atomic.Int32
	var operationPending atomic.Bool
	argo := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodPost {
			var body struct {
				Revision string `json:"revision"`
			}
			if err := json.NewDecoder(r.Body).Decode(&body); err != nil || body.Revision != expectedRevision {
				t.Errorf("executor received revision %q, err=%v", body.Revision, err)
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			syncCount.Add(1)
			w.WriteHeader(http.StatusOK)
			return
		}
		revision := "f33f67af41b9b361ea93fefed346d4c2a01ca201"
		if syncCount.Load() > 0 {
			revision = expectedRevision
		}
		operation := "null"
		if operationPending.Load() {
			operation = `{ "sync": {} }`
		}
		fmt.Fprintf(w, `{"metadata":{"name":"demo","namespace":"argocd"},"operation":%s,
			"spec":{"project":"platform","source":{"repoURL":"https://git.example.test/team/infra.git","path":"demo"}},
			"status":{"sync":{"status":"Synced","revision":%q},"health":{"status":"Healthy"},
			"history":[{"id":1,"revision":%q,"deployedAt":"2026-01-02T11:10:00Z","source":{"repoURL":"https://git.example.test/team/infra.git","path":"demo"}}]}}`, operation, expectedRevision, revision)
	}))
	defer argo.Close()
	provider, err := argocd.New(argo.URL, "test-token", []argocd.Binding{{
		RepositoryID: repo.ID, Repository: "alice/delivery", Environment: "prod", Project: "platform",
		Namespace: "argocd", Application: "demo", AllowSync: true,
	}})
	if err != nil {
		t.Fatal(err)
	}
	th.h.ArgoCD = provider

	const base = "/api/repos/alice/delivery"
	if status := th.reqJSON("POST", base+"/environments", sess, map[string]any{"name": "prod", "require_approval": true}, nil); status != http.StatusOK {
		t.Fatalf("create environment: %d", status)
	}
	var deployment store.Deployment
	status := th.reqJSON("POST", base+"/environments/prod/deployments", sess, map[string]any{
		"commit_sha": "service-source", "branch": "main", "gitops_revision": expectedRevision,
	}, &deployment)
	if status != http.StatusCreated || deployment.State != "pending" || deployment.GitOpsRevision != expectedRevision {
		t.Fatalf("created deployment: %d, %+v", status, deployment)
	}
	path := base + "/deployments/" + strconv.FormatInt(deployment.ID, 10)
	if status := th.reqJSON("POST", path+"/sync", sess, nil, nil); status != http.StatusConflict || syncCount.Load() != 0 {
		t.Fatalf("unapproved deployment sync status %d, calls %d", status, syncCount.Load())
	}
	if status := th.reqJSON("POST", path+"/approve", sess, nil, &deployment); status != http.StatusOK {
		t.Fatalf("approve: %d", status)
	}
	var observed struct {
		store.DeploymentDelivery
		Ready   bool `json:"ready"`
		CanSync bool `json:"can_sync"`
	}
	if status := th.reqJSON("GET", path+"/delivery", sess, nil, &observed); status != http.StatusOK || observed.Ready || !observed.CanSync {
		t.Fatalf("before sync: %d, %+v", status, observed)
	}
	if status := th.reqJSON("POST", path+"/sync", sess, nil, nil); status != http.StatusAccepted {
		t.Fatalf("approved sync: %d", status)
	}
	if status := th.reqJSON("POST", path+"/sync", sess, nil, nil); status != http.StatusConflict || syncCount.Load() != 1 {
		t.Fatalf("repeated sync status %d, calls %d", status, syncCount.Load())
	}
	if status := th.reqJSON("GET", path+"/delivery", sess, nil, &observed); status != http.StatusOK ||
		!observed.Ready || observed.CanSync || observed.Revision != expectedRevision || observed.SyncRequest != "submitted" {
		t.Fatalf("after sync: %d, %+v", status, observed)
	}
	operationPending.Store(true)
	if status := th.reqJSON("GET", path+"/delivery", sess, nil, &observed); status != http.StatusOK || observed.Ready || observed.CanSync {
		t.Fatalf("delivery with an unsettled operation: %d, %+v", status, observed)
	}
	got, err := th.store.GetDeployment(t.Context(), deployment.ID)
	if err != nil || got.State != "in_progress" {
		t.Fatalf("executor observation altered CI state: %+v, %v", got, err)
	}
}
