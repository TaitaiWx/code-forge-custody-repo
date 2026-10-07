package http

import (
	"encoding/json"
	"net/http"
	"strconv"

	"github.com/go-chi/chi/v5"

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

func (h *Handler) handleListEnvironments(w http.ResponseWriter, r *http.Request) {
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
		out = append(out, row)
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) handleCreateOrUpdateEnvironment(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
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
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "environment.upsert", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"env": req.Name, "require_approval": req.RequireApproval})
	httpx.WriteJSON(w, http.StatusOK, env)
}

func (h *Handler) handleDeleteEnvironment(w http.ResponseWriter, r *http.Request) {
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
	CommitSHA   string `json:"commit_sha"`
	Branch      string `json:"branch"`
	Description string `json:"description"`
	LogURL      string `json:"log_url"`
}

// POST /repos/x/y/environments/{env}/deployments — manually trigger a deployment.
// If the environment requires approval, the row starts in 'pending'. Otherwise
// 'in_progress' (caller's CD job will POST status updates).
func (h *Handler) handleCreateDeployment(w http.ResponseWriter, r *http.Request) {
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
	u := auth.FromContext(r.Context())
	state := "in_progress"
	if env.RequireApproval {
		state = "pending"
	}
	d, err := h.Store.CreateDeployment(r.Context(), store.Deployment{
		RepoID:          repo.ID,
		EnvironmentID:   env.ID,
		EnvironmentName: env.Name,
		CommitSHA:       req.CommitSHA,
		Branch:          req.Branch,
		State:           state,
		Description:     req.Description,
		LogURL:          req.LogURL,
		TriggeredBy:     u.ID,
		TriggeredByName: u.Username,
	})
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "deployment.create", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"env": env.Name, "sha": req.CommitSHA, "state": state})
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

func (h *Handler) handleUpdateDeployment(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "bad id")
		return
	}
	var req deployUpdateReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.State != "in_progress" && req.State != "success" && req.State != "failed" {
		httpx.WriteError(w, http.StatusBadRequest, "state must be in_progress / success / failed")
		return
	}
	if err := h.Store.UpdateDeploymentState(r.Context(), id, req.State, req.LogURL); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	d, _ := h.Store.GetDeployment(r.Context(), id)
	h.Audit(r, "deployment.update", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"id": id, "state": req.State})
	go h.Events.Emit(r.Context(), repo.ID, "deployment."+req.State, map[string]any{
		"deployment": d,
		"repo":       map[string]any{"owner": repo.OwnerUsername, "name": repo.Name},
	})
	httpx.WriteJSON(w, http.StatusOK, d)
}

// POST /repos/x/y/deployments/{id}/approve — manual gate approval.
func (h *Handler) handleApproveDeployment(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "bad id")
		return
	}
	u := auth.FromContext(r.Context())
	if err := h.Store.ApproveDeployment(r.Context(), id, u.ID, u.Username); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "deployment.approve", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"id": id})
	d, _ := h.Store.GetDeployment(r.Context(), id)
	// Re-enqueue the parked pipeline so the parked job actually runs.
	if d != nil && d.PipelineID > 0 && h.CI != nil {
		h.CI.Enqueue(d.PipelineID)
	}
	httpx.WriteJSON(w, http.StatusOK, d)
}

// POST /repos/x/y/deployments/{id}/reject
func (h *Handler) handleRejectDeployment(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "bad id")
		return
	}
	u := auth.FromContext(r.Context())
	if err := h.Store.RejectDeployment(r.Context(), id, u.ID, u.Username); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "deployment.reject", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"id": id})
	d, _ := h.Store.GetDeployment(r.Context(), id)
	httpx.WriteJSON(w, http.StatusOK, d)
}

func (h *Handler) handleListDeployments(w http.ResponseWriter, r *http.Request) {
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
