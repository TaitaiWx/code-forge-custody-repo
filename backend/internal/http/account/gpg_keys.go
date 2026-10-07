package account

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

// --- GPG keys ---

type gpgKeyDTO struct {
	ID          int64  `json:"id"`
	KeyID       string `json:"key_id"`
	Fingerprint string `json:"fingerprint"`
	Emails      string `json:"emails"`
	CreatedAt   string `json:"created_at"`
}

func (h *Handler) ListGPGKeys(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	keys, err := h.Store.ListGPGKeys(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]gpgKeyDTO, 0, len(keys))
	for _, k := range keys {
		out = append(out, gpgKeyDTO{
			ID: k.ID, KeyID: k.KeyID, Fingerprint: k.Fingerprint, Emails: k.Emails,
			CreatedAt: k.CreatedAt.Format("2006-01-02T15:04:05Z"),
		})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type addGPGKeyReq struct {
	PublicKey string `json:"public_key"` // ASCII-armored
}

func (h *Handler) AddGPGKey(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req addGPGKeyReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	keyID, fp, emails, err := gitsvc.FingerprintFromArmoredKey(req.PublicKey)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid armored key: "+err.Error())
		return
	}
	id, err := h.Store.AddGPGKey(r.Context(), u.ID, keyID, fp, req.PublicKey, emails)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id, "key_id": keyID, "fingerprint": fp, "emails": emails})
}

func (h *Handler) DeleteGPGKey(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	if err := h.Store.DeleteGPGKey(r.Context(), u.ID, id); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}
