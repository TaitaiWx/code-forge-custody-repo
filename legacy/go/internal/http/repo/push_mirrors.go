package repo

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"strings"
	"time"
	"unicode"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/mirror"
	"github.com/fengwenxuan/forged/internal/store"
)

func (h *Handler) loadPushMirrorRepo(w http.ResponseWriter, r *http.Request) (*store.Repo, bool) {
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

func (h *Handler) ListPushMirrors(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadPushMirrorRepo(w, r)
	if !ok {
		return
	}
	rows, err := h.Store.ListPushMirrors(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not read push mirrors")
		return
	}
	w.Header().Set("Cache-Control", "private, no-store")
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"available": h.PushMirrors.Policy.Available(), "mirrors": rows})
}

func (h *Handler) validMirrorDestination(w http.ResponseWriter, raw string) (string, bool) {
	canonical, err := h.PushMirrors.Policy.Destination(strings.TrimSpace(raw))
	switch {
	case errors.Is(err, mirror.ErrDestinationNotAllowed):
		httpx.WriteError(w, http.StatusForbidden, err.Error())
	case err != nil:
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
	default:
		return canonical, true
	}
	return "", false
}

func decodePushMirror(w http.ResponseWriter, r *http.Request, target any) bool {
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, 8<<10))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(target); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid push mirror configuration")
		return false
	}
	return true
}

type pushMirrorChanges struct {
	Username          *string `json:"username"`
	Token             *string `json:"token"`
	Enabled           *bool   `json:"enabled"`
	PruneDeleted      *bool   `json:"prune_deleted"`
	OverwriteDiverged *bool   `json:"overwrite_diverged"`
}

func (h *Handler) applyPushMirrorChanges(w http.ResponseWriter, config *store.PushMirror, changes pushMirrorChanges) bool {
	if changes.Username != nil {
		config.Username = strings.TrimSpace(*changes.Username)
	}
	if len(config.Username) > 256 || strings.Contains(config.Username, ":") || strings.IndexFunc(config.Username, unicode.IsControl) >= 0 {
		httpx.WriteError(w, http.StatusBadRequest, "invalid mirror username")
		return false
	}
	if changes.Token != nil {
		token := *changes.Token
		if len(token) > 4096 || strings.IndexFunc(token, unicode.IsControl) >= 0 {
			httpx.WriteError(w, http.StatusBadRequest, "invalid mirror token")
			return false
		}
		config.Credential = ""
		if token != "" {
			sealed, err := store.EncryptSecret(h.SecretKey, token)
			if err != nil {
				httpx.WriteError(w, http.StatusServiceUnavailable, "could not encrypt the mirror credential")
				return false
			}
			config.Credential = sealed
		}
	}
	if config.Credential != "" && config.Username == "" {
		httpx.WriteError(w, http.StatusBadRequest, "a username is required for a mirror token")
		return false
	}
	if changes.Enabled != nil {
		config.Enabled = *changes.Enabled
	}
	if changes.PruneDeleted != nil {
		config.PruneDeleted = *changes.PruneDeleted
	}
	if changes.OverwriteDiverged != nil {
		config.OverwriteDiverged = *changes.OverwriteDiverged
	}
	return true
}

func (h *Handler) CreatePushMirror(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadPushMirrorRepo(w, r)
	if !ok {
		return
	}
	var request struct {
		URL string `json:"url"`
		pushMirrorChanges
	}
	if !decodePushMirror(w, r, &request) {
		return
	}
	canonical, ok := h.validMirrorDestination(w, request.URL)
	if !ok {
		return
	}
	config := store.PushMirror{RepoID: repo.ID, URL: canonical, Enabled: true}
	if !h.applyPushMirrorChanges(w, &config, request.pushMirrorChanges) {
		return
	}
	lock, _ := h.lockSettingsRepoLocation(w, r, repo, false)
	if lock == nil {
		return
	}
	defer lock.Close()
	id, err := h.Store.CreatePushMirror(r.Context(), &config)
	if !writeMirrorResultError(w, err) {
		h.auditPushMirror(r, repo, id, "create")
		h.writePushMirror(w, r, repo.ID, id, http.StatusCreated)
	}
}

func (h *Handler) ChangePushMirror(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadPushMirrorRepo(w, r)
	if !ok {
		return
	}
	id, ok := pushMirrorID(w, r)
	if !ok {
		return
	}
	location, _ := h.lockSettingsRepoLocation(w, r, repo, false)
	if location == nil {
		return
	}
	defer location.Close()
	if _, err := h.Store.GetPushMirror(r.Context(), repo.ID, id); writeMirrorResultError(w, err) {
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 5*time.Second)
	defer cancel()
	lock, err := h.Git.LockPushMirror(ctx, id)
	if err != nil {
		w.Header().Set("Retry-After", "1")
		httpx.WriteError(w, http.StatusConflict, "push mirror is synchronizing; retry shortly")
		return
	}
	defer lock.Close()
	if r.Method == http.MethodDelete {
		if !writeMirrorResultError(w, h.Store.DeletePushMirror(r.Context(), repo.ID, id)) {
			h.auditPushMirror(r, repo, id, "delete")
			w.WriteHeader(http.StatusNoContent)
		}
		return
	}
	config, err := h.Store.GetPushMirror(r.Context(), repo.ID, id)
	if writeMirrorResultError(w, err) {
		return
	}
	var request pushMirrorChanges
	if !decodePushMirror(w, r, &request) || !h.applyPushMirrorChanges(w, config, request) {
		return
	}
	if config.Enabled {
		if _, ok := h.validMirrorDestination(w, config.URL); !ok {
			return
		}
	}
	if !writeMirrorResultError(w, h.Store.UpdatePushMirror(r.Context(), config)) {
		h.auditPushMirror(r, repo, id, "update")
		h.writePushMirror(w, r, repo.ID, id, http.StatusOK)
	}
}

func (h *Handler) RequestPushMirrorSync(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadPushMirrorRepo(w, r)
	if !ok {
		return
	}
	id, ok := pushMirrorID(w, r)
	if !ok {
		return
	}
	location, repo := h.lockSettingsRepoLocation(w, r, repo, false)
	if location == nil {
		return
	}
	defer location.Close()
	lock, err := h.Git.TryLockPushMirror(id)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not lock the push mirror")
		return
	}
	if lock == nil {
		httpx.WriteError(w, http.StatusConflict, "push mirror is already synchronizing")
		return
	}
	defer lock.Close()
	config, err := h.Store.GetPushMirror(r.Context(), repo.ID, id)
	if writeMirrorResultError(w, err) {
		return
	}
	if !config.Enabled || repo.IsArchived {
		httpx.WriteError(w, http.StatusConflict, "synchronization requires an enabled mirror and an active repository")
		return
	}
	if _, ok := h.validMirrorDestination(w, config.URL); !ok {
		return
	}
	if !writeMirrorResultError(w, h.Store.RequestPushMirrorSync(r.Context(), repo.ID, id)) {
		h.auditPushMirror(r, repo, id, "sync")
		h.writePushMirror(w, r, repo.ID, id, http.StatusAccepted)
	}
}

func pushMirrorID(w http.ResponseWriter, r *http.Request) (int64, bool) {
	id, err := strconv.ParseInt(chi.URLParam(r, "mirror_id"), 10, 64)
	if err != nil || id <= 0 {
		httpx.WriteError(w, http.StatusNotFound, "push mirror not found")
		return 0, false
	}
	return id, true
}

func writeMirrorResultError(w http.ResponseWriter, err error) bool {
	if err == nil {
		return false
	}
	switch {
	case errors.Is(err, store.ErrNotFound):
		httpx.WriteError(w, http.StatusNotFound, "push mirror not found")
	case errors.Is(err, store.ErrPushMirrorLimit), errors.Is(err, store.ErrPushMirrorExists):
		httpx.WriteError(w, http.StatusConflict, err.Error())
	default:
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not update push mirror")
	}
	return true
}

func (h *Handler) writePushMirror(w http.ResponseWriter, r *http.Request, repoID, id int64, status int) {
	config, err := h.Store.GetPushMirror(r.Context(), repoID, id)
	if !writeMirrorResultError(w, err) {
		w.Header().Set("Cache-Control", "private, no-store")
		httpx.WriteJSON(w, status, config)
	}
}

func (h *Handler) auditPushMirror(r *http.Request, repo *store.Repo, id int64, operation string) {
	h.Audit(r, "repo.push_mirror."+operation, "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name, map[string]any{"mirror_id": id})
}
