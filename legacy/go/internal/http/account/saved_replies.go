package account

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

// --- Saved replies ---

type savedReplyDTO struct {
	ID    int64  `json:"id"`
	Title string `json:"title"`
	Body  string `json:"body"`
}

func (h *Handler) ListSavedReplies(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	rs, err := h.Store.ListSavedReplies(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]savedReplyDTO, 0, len(rs))
	for _, sr := range rs {
		out = append(out, savedReplyDTO{ID: sr.ID, Title: sr.Title, Body: sr.Body})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type createSavedReplyReq struct {
	Title string `json:"title"`
	Body  string `json:"body"`
}

func (h *Handler) CreateSavedReply(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req createSavedReplyReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	id, err := h.Store.CreateSavedReply(r.Context(), u.ID, req.Title, req.Body)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id})
}

func (h *Handler) DeleteSavedReply(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	if err := h.Store.DeleteSavedReply(r.Context(), u.ID, id); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}
