package pipeline

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/argocd"
	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// =============================================================================
// Environments
// =============================================================================

type envReq struct {
	Name            string `json:"name"`
	URL             string `json:"url"`
	Description     string `json:"description"`
	RequireApproval bool   `json:"require_approval"`
	BranchPattern   string `json:"branch_pattern"`
}

func (h *Handler) ListEnvironments(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	envs, err := h.Store.ListEnvironments(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if envs == nil {
		envs = []store.Environment{}
	}
	// Also include the latest deployment per env so the UI can render status chips.
	latest, _ := h.Store.LatestDeploymentByEnv(r.Context(), repo.ID)
	out := make([]map[string]any, 0, len(envs))
	for _, e := range envs {
		row := map[string]any{"environment": e}
		if d := latest[e.Name]; d != nil {
			row["latest"] = d
		}
		if _, ok := h.ArgoCD.Binding(repo.ID, repo.OwnerUsername, repo.Name, e.Name); ok {
			row["delivery_provider"] = "argocd"
		}
		out = append(out, row)
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) CreateOrUpdateEnvironment(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepoAdmin(w, r)
	if !ok {
		return
	}
	var req envReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.Name == "" {
		httpx.WriteError(w, http.StatusBadRequest, "name required")
		return
	}
	env, err := h.Store.UpsertEnvironment(r.Context(), store.Environment{
		RepoID: repo.ID, Name: req.Name, URL: req.URL, Description: req.Description,
		RequireApproval: req.RequireApproval, BranchPattern: req.BranchPattern,
	})
	if errors.Is(err, store.ErrInvalidEnvironmentBranchPattern) {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "environment.upsert", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"env": req.Name, "require_approval": req.RequireApproval})
	httpx.WriteJSON(w, http.StatusOK, env)
}

func (h *Handler) DeleteEnvironment(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepoAdmin(w, r)
	if !ok {
		return
	}
	envName := chi.URLParam(r, "env")
	env, err := h.Store.GetEnvironment(r.Context(), repo.ID, envName)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "environment not found")
		return
	}
	if err := h.Store.DeleteEnvironment(r.Context(), env.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "environment.delete", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name, map[string]any{"env": envName})
	w.WriteHeader(http.StatusNoContent)
}

// =============================================================================
// Deployments
// =============================================================================

type deployReq struct {
	CommitSHA      string `json:"commit_sha"`
	Branch         string `json:"branch"`
	Description    string `json:"description"`
	LogURL         string `json:"log_url"`
	GitOpsRevision string `json:"gitops_revision"`
}

// POST /repos/x/y/environments/{env}/deployments — manually trigger a deployment.
// If the environment requires approval, the row starts in 'pending'. Otherwise
// 'in_progress' (caller's CD job will POST status updates).
func (h *Handler) CreateDeployment(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	envName := chi.URLParam(r, "env")
	env, err := h.Store.GetEnvironment(r.Context(), repo.ID, envName)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "environment not found")
		return
	}
	var req deployReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.CommitSHA == "" {
		httpx.WriteError(w, http.StatusBadRequest, "commit_sha required")
		return
	}
	binding, mapped := h.ArgoCD.Binding(repo.ID, repo.OwnerUsername, repo.Name, env.Name)
	if req.GitOpsRevision != "" && (!mapped || !argocd.IsRevision(req.GitOpsRevision)) {
		httpx.WriteError(w, http.StatusBadRequest, "gitops_revision requires a mapped environment and a full Git commit SHA")
		return
	}
	branch := strings.TrimPrefix(req.Branch, "refs/heads/")
	if !env.AllowsBranch(branch) {
		httpx.WriteError(w, http.StatusForbidden, store.ErrDeploymentBranchRestricted.Error())
		return
	}
	if env.BranchPattern != "" {
		branches, err := h.Git.Branches(repo.OwnerUsername, repo.Name)
		if err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, "could not verify deployment branch")
			return
		}
		matches := false
		for _, tip := range branches {
			if tip.Name == branch && strings.EqualFold(tip.Commit, req.CommitSHA) {
				req.CommitSHA = tip.Commit
				matches = true
				break
			}
		}
		if !matches {
			httpx.WriteError(w, http.StatusBadRequest, "commit_sha must match the head of the protected deployment branch")
			return
		}
	}
	u := auth.FromContext(r.Context())
	d, err := h.Store.CreateDeployment(r.Context(), store.Deployment{
		RepoID:          repo.ID,
		EnvironmentID:   env.ID,
		EnvironmentName: env.Name,
		CommitSHA:       req.CommitSHA,
		Branch:          branch,
		State:           "in_progress",
		Description:     req.Description,
		LogURL:          req.LogURL,
		TriggeredBy:     u.ID,
		TriggeredByName: u.Username,
		GitOpsRevision:  strings.ToLower(req.GitOpsRevision),
		ArgoApplication: binding.Application,
		ArgoNamespace:   binding.Namespace,
		ArgoProject:     binding.Project,
	})
	if errors.Is(err, store.ErrDeploymentBranchRestricted) {
		httpx.WriteError(w, http.StatusForbidden, err.Error())
		return
	}
	if errors.Is(err, store.ErrNotFound) {
		httpx.WriteError(w, http.StatusNotFound, "environment not found")
		return
	}
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "deployment.create", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"env": env.Name, "sha": req.CommitSHA, "gitops_revision": d.GitOpsRevision, "state": d.State})
	go h.Events.Emit(r.Context(), repo.ID, "deployment.created", map[string]any{
		"deployment": d,
		"repo":       map[string]any{"owner": repo.OwnerUsername, "name": repo.Name},
	})
	httpx.WriteJSON(w, http.StatusCreated, d)
}

// PATCH /repos/x/y/deployments/{id} — update state. Caller is the running
// deploy job (uses Bearer token + has write access).
type deployUpdateReq struct {
	State  string `json:"state"` // 'in_progress' | 'success' | 'failed'
	LogURL string `json:"log_url"`
}

func (h *Handler) UpdateDeployment(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	deployment, ok := h.loadDeployment(w, r, repo.ID)
	if !ok {
		return
	}
	id := deployment.ID
	var req deployUpdateReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.State != "in_progress" && req.State != "success" && req.State != "failed" {
		httpx.WriteError(w, http.StatusBadRequest, "state must be in_progress / success / failed")
		return
	}
	if err := h.Store.ReportDeploymentState(r.Context(), repo.ID, id, req.State, req.LogURL); err != nil {
		writeDeploymentTransitionError(w, err)
		return
	}
	d, ok := h.loadDeployment(w, r, repo.ID)
	if !ok {
		return
	}
	h.Audit(r, "deployment.update", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"id": id, "state": req.State})
	go h.Events.Emit(r.Context(), repo.ID, "deployment."+req.State, map[string]any{
		"deployment": d,
		"repo":       map[string]any{"owner": repo.OwnerUsername, "name": repo.Name},
	})
	httpx.WriteJSON(w, http.StatusOK, d)
}

// POST /repos/x/y/deployments/{id}/approve — manual gate approval.
func (h *Handler) ApproveDeployment(w http.ResponseWriter, r *http.Request) {
	h.resolveDeploymentApproval(w, r, true)
}

// POST /repos/x/y/deployments/{id}/reject
func (h *Handler) RejectDeployment(w http.ResponseWriter, r *http.Request) {
	h.resolveDeploymentApproval(w, r, false)
}

func (h *Handler) resolveDeploymentApproval(w http.ResponseWriter, r *http.Request, approve bool) {
	repo, ok := h.loadRepoAdmin(w, r)
	if !ok {
		return
	}
	deployment, ok := h.loadDeployment(w, r, repo.ID)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	id := deployment.ID
	var action string
	var err error
	if approve {
		action = "deployment.approve"
		err = h.Store.ApproveDeployment(r.Context(), repo.ID, id, u.ID, u.Username)
	} else {
		action = "deployment.reject"
		err = h.Store.RejectDeployment(r.Context(), repo.ID, id, u.ID, u.Username)
	}
	if err != nil {
		writeDeploymentTransitionError(w, err)
		return
	}
	h.Audit(r, action, "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"id": id, "gitops_revision": deployment.GitOpsRevision})
	if deployment.PipelineID > 0 && h.CI != nil {
		h.CI.Enqueue(deployment.PipelineID)
	}
	d, ok := h.loadDeployment(w, r, repo.ID)
	if !ok {
		return
	}
	httpx.WriteJSON(w, http.StatusOK, d)
}

func (h *Handler) loadRepoAdmin(w http.ResponseWriter, r *http.Request) (*store.Repo, bool) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return nil, false
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepoCtx(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "repository admin access required")
		return nil, false
	}
	return repo, true
}

func (h *Handler) loadDeployment(w http.ResponseWriter, r *http.Request, repoID int64) (*store.Deployment, bool) {
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil || id <= 0 {
		httpx.WriteError(w, http.StatusBadRequest, "invalid deployment id")
		return nil, false
	}
	deployment, err := h.Store.GetRepoDeployment(r.Context(), repoID, id)
	if errors.Is(err, store.ErrNotFound) {
		httpx.WriteError(w, http.StatusNotFound, "deployment not found")
		return nil, false
	}
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not load deployment")
		return nil, false
	}
	return deployment, true
}

func writeDeploymentTransitionError(w http.ResponseWriter, err error) {
	if errors.Is(err, store.ErrDeploymentBranchRestricted) {
		httpx.WriteError(w, http.StatusForbidden, err.Error())
		return
	}
	if errors.Is(err, store.ErrNotFound) {
		httpx.WriteError(w, http.StatusConflict, "deployment state does not allow this transition")
		return
	}
	httpx.WriteError(w, http.StatusInternalServerError, "could not update deployment")
}

func (h *Handler) ListDeployments(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	envName := r.URL.Query().Get("env")
	limit := httpx.AtoiDefault(r.URL.Query().Get("limit"), 50)
	deps, err := h.Store.ListDeployments(r.Context(), repo.ID, envName, limit)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if deps == nil {
		deps = []store.Deployment{}
	}
	httpx.WriteJSON(w, http.StatusOK, deps)
}
