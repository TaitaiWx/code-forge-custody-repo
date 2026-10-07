package http

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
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
	keys, err := h.store.ListSSHKeysForUser(r.Context(), u.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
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
	writeJSON(w, http.StatusOK, out)
}

type addKeyReq struct {
	Title     string `json:"title"`
	PublicKey string `json:"public_key"`
}

func (h *Handler) handleAddKey(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req addKeyReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	id, err := h.store.AddSSHKey(r.Context(), u.ID, req.Title, req.PublicKey)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	writeJSON(w, http.StatusCreated, map[string]any{"id": id})
}

func (h *Handler) handleDeleteKey(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	idStr := chi.URLParam(r, "id")
	id, err := strconv.ParseInt(idStr, 10, 64)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid id")
		return
	}
	if err := h.store.DeleteSSHKey(r.Context(), u.ID, id); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			writeError(w, http.StatusNotFound, "not found")
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}
