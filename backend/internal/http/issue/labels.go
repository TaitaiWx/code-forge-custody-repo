package issue

import (
	"encoding/json"
	"net/http"
	"strconv"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- Labels ---

type labelDTO struct {
	ID          int64  `json:"id"`
	Name        string `json:"name"`
	Color       string `json:"color"`
	Description string `json:"description"`
}

func toLabelDTO(l *store.Label) labelDTO {
	return labelDTO{ID: l.ID, Name: l.Name, Color: l.Color, Description: l.Description}
}

func (h *Handler) ListLabels(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	ls, err := h.Store.ListLabels(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]labelDTO, 0, len(ls))
	for _, l := range ls {
		out = append(out, toLabelDTO(l))
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type createLabelReq struct {
	Name        string `json:"name"`
	Color       string `json:"color"`
	Description string `json:"description"`
}

func (h *Handler) CreateLabel(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	var req createLabelReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	id, err := h.Store.CreateLabel(r.Context(), repo.ID, req.Name, req.Color, req.Description)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id})
}

func (h *Handler) DeleteLabel(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	if err := h.Store.DeleteLabel(r.Context(), repo.ID, id); err != nil {
		httpx.WriteError(w, http.StatusNotFound, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

type setLabelsReq struct {
	LabelIDs []int64 `json:"label_ids"`
}

func (h *Handler) SetIssueLabels(w http.ResponseWriter, r *http.Request) {
	issue, repo, ok := h.LoadIssue(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	var req setLabelsReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.Store.SetIssueLabels(r.Context(), issue.ID, req.LabelIDs); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) SetPRLabels(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	var req setLabelsReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.Store.SetPRLabels(r.Context(), pr.ID, req.LabelIDs); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}
