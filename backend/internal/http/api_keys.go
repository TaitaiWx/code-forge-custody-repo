package http

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

type sshKeyDTO struct {
	ID          int64   `json:"id"`
	Title       string  `json:"title"`
	Fingerprint string  `json:"fingerprint"`
	PublicKey   string  `json:"public_key"`
	CreatedAt   string  `json:"created_at"`
	LastUsedAt  *string `json:"last_used_at,omitempty"`
}

func (h *Handler) handleListKeys(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	keys, err := h.Store.ListSSHKeysForUser(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]sshKeyDTO, 0, len(keys))
	for _, k := range keys {
		dto := sshKeyDTO{
			ID:          k.ID,
			Title:       k.Title,
			Fingerprint: k.Fingerprint,
			PublicKey:   k.PublicKey,
			CreatedAt:   k.CreatedAt.Format("2006-01-02T15:04:05Z"),
		}
		if k.LastUsedAt != nil {
			s := k.LastUsedAt.Format("2006-01-02T15:04:05Z")
			dto.LastUsedAt = &s
		}
		out = append(out, dto)
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type addKeyReq struct {
	Title     string `json:"title"`
	PublicKey string `json:"public_key"`
}

func (h *Handler) handleAddKey(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req addKeyReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	id, err := h.Store.AddSSHKey(r.Context(), u.ID, req.Title, req.PublicKey)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id})
}

func (h *Handler) handleDeleteKey(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	idStr := chi.URLParam(r, "id")
	id, err := strconv.ParseInt(idStr, 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	if err := h.Store.DeleteSSHKey(r.Context(), u.ID, id); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}
