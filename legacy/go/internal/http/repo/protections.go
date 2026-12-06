package repo

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- Branch protection ---

type protectionDTO struct {
	ID                     int64  `json:"id"`
	Pattern                string `json:"pattern"`
	RequirePR              bool   `json:"require_pr"`
	BlockForcePush         bool   `json:"block_force_push"`
	BlockDeletion          bool   `json:"block_deletion"`
	RequireCodeownerReview bool   `json:"require_codeowner_review"`
	RequiredApprovals      int    `json:"required_approvals"`
	CreatedAt              string `json:"created_at"`
}

func (h *Handler) ListProtections(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepoCtx(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	ps, err := h.Store.ListProtections(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]protectionDTO, 0, len(ps))
	for _, p := range ps {
		out = append(out, protectionDTO{
			ID: p.ID, Pattern: p.Pattern,
			RequirePR: p.RequirePR, BlockForcePush: p.BlockForcePush, BlockDeletion: p.BlockDeletion,
			RequireCodeownerReview: p.RequireCodeownerReview,
			RequiredApprovals:      p.RequiredApprovals,
			CreatedAt:              p.CreatedAt.Format("2006-01-02T15:04:05Z"),
		})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type createProtectionReq struct {
	Pattern                string `json:"pattern"`
	RequirePR              bool   `json:"require_pr"`
	BlockForcePush         bool   `json:"block_force_push"`
	BlockDeletion          bool   `json:"block_deletion"`
	RequireCodeownerReview *bool  `json:"require_codeowner_review"`
	RequiredApprovals      *int   `json:"required_approvals"`
}

func (h *Handler) CreateProtection(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepoCtx(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	var req createProtectionReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.Pattern == "" {
		httpx.WriteError(w, http.StatusBadRequest, "pattern required")
		return
	}
	if req.RequiredApprovals != nil {
		if *req.RequiredApprovals < 0 || *req.RequiredApprovals > store.MaxGroupApprovals {
			httpx.WriteError(w, http.StatusBadRequest, "required_approvals must be between 0 and 100")
			return
		}
		if *req.RequiredApprovals > 0 {
			req.RequirePR = true
		}
	}
	lock, err := h.Git.LockMergeQueue(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusConflict, "repository policy is busy")
		return
	}
	defer lock.Close()
	if req.RequirePR || (req.RequireCodeownerReview != nil && *req.RequireCodeownerReview) {
		if err := gitsvc.EnsureManagedPreReceiveHook(h.Git.Path(repo.OwnerUsername, repo.Name)); err != nil {
			httpx.WriteError(w, http.StatusConflict, "pull request protection requires the Forge-managed pre-receive hook")
			return
		}
	}
	id, err := h.Store.SaveProtection(r.Context(), repo.ID, req.Pattern, req.RequirePR, req.BlockForcePush,
		req.BlockDeletion, req.RequireCodeownerReview, req.RequiredApprovals)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "protection.create", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"id": id, "pattern": req.Pattern, "require_pr": req.RequirePR, "block_force_push": req.BlockForcePush,
			"block_deletion": req.BlockDeletion, "require_codeowner_review": req.RequireCodeownerReview,
			"required_approvals": req.RequiredApprovals})
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id})
}

func (h *Handler) DeleteProtection(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepoCtx(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	lock, err := h.Git.LockMergeQueue(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusConflict, "repository policy is busy")
		return
	}
	defer lock.Close()
	if err := h.Store.DeleteProtection(r.Context(), repo.ID, id); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "protection.delete", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name, map[string]any{"id": id})
	w.WriteHeader(http.StatusNoContent)
}
