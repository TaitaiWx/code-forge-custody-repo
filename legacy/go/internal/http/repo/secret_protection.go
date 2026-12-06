package repo

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"time"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/secretscan"
	"github.com/fengwenxuan/forged/internal/store"
)

type secretScanEvent struct {
	ID    int64     `json:"id"`
	At    time.Time `json:"at"`
	Actor string    `json:"actor"`
	httpx.SecretScanDetail
}

func (h *Handler) SecretProtection(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.secretProtectionAdmin(w, r)
	if !ok {
		return
	}
	ctx := r.Context()
	policy, err := h.Store.RepoSecretProtectionPolicy(ctx, repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not load secret protection")
		return
	}
	audit, err := h.Store.ListAuditEvents(ctx, store.AuditFilter{
		Action: httpx.SecretScanAuditAction, TargetType: "repo", TargetID: repo.ID, Limit: 30,
	})
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not load scan history")
		return
	}
	events := make([]secretScanEvent, 0, len(audit))
	for _, item := range audit {
		event := secretScanEvent{ID: item.ID, At: item.TS, Actor: item.ActorName}
		if err := json.Unmarshal([]byte(item.Detail), &event.SecretScanDetail); err == nil {
			events = append(events, event)
		}
	}
	w.Header().Set("Cache-Control", "private, no-store")
	httpx.WriteJSON(w, http.StatusOK, struct {
		store.SecretProtectionPolicy
		Events []secretScanEvent `json:"events"`
	}{policy, events})
}

func (h *Handler) ConfigureSecretProtection(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.secretProtectionAdmin(w, r)
	if !ok {
		return
	}
	var req struct {
		Mode store.SecretProtectionMode `json:"mode"`
	}
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 4096)).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid secret protection settings")
		return
	}
	switch req.Mode {
	case store.SecretProtectionDisabled, store.SecretProtectionMonitor, store.SecretProtectionBlock:
	default:
		httpx.WriteError(w, http.StatusBadRequest, store.ErrSecretProtectionMode.Error())
		return
	}
	unlock := h.lockPushPolicyEdit(w, r, repo)
	if unlock == nil {
		return
	}
	defer unlock()
	if req.Mode != store.SecretProtectionDisabled {
		if err := gitsvc.EnsureManagedPreReceiveHook(h.Git.Path(repo.OwnerUsername, repo.Name)); err != nil {
			httpx.WriteError(w, http.StatusConflict, "secret protection requires the Forge-managed pre-receive hook")
			return
		}
	}
	if err := h.Store.SetRepoSecretProtection(r.Context(), repo.ID, req.Mode); err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not update secret protection")
		return
	}
	h.Audit(r, "repo.secret_protection.configure", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"mode": req.Mode})
	policy, err := h.Store.RepoSecretProtectionPolicy(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not load secret protection")
		return
	}
	httpx.WriteJSON(w, http.StatusOK, policy)
}

func (h *Handler) ScanRepositorySecrets(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.secretProtectionAdmin(w, r)
	if !ok {
		return
	}
	if r.URL.Query().Get("background") == "1" {
		h.queueSecretHistory(w, r, repo)
		return
	}
	u := auth.FromContext(r.Context())
	scan, err := h.ScanSecretHistory(r.Context(), repo, u.Username)
	if err != nil && !errors.Is(err, secretscan.ErrLimit) && !errors.Is(err, context.DeadlineExceeded) {
		httpx.WriteError(w, http.StatusServiceUnavailable, "historical secret scan unavailable")
		return
	}
	w.Header().Set("Cache-Control", "private, no-store")
	httpx.WriteJSON(w, http.StatusOK, scan)
}

func (h *Handler) secretProtectionAdmin(w http.ResponseWriter, r *http.Request) (*store.Repo, bool) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return nil, false
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepoCtx(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "repository administrator required")
		return nil, false
	}
	return repo, true
}
