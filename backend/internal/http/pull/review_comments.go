package pull

import (
	"encoding/json"
	"net/http"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

func (h *Handler) ListReviewComments(w http.ResponseWriter, r *http.Request) {
	pr, _, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	cs, err := h.Store.ListReviewComments(r.Context(), pr.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]httpx.ReviewDTO, 0, len(cs))
	for _, c := range cs {
		out = append(out, httpx.ToReviewDTO(c))
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type addReviewReq struct {
	File string `json:"file"`
	Line int    `json:"line"`
	Side string `json:"side"`
	Body string `json:"body"`
}

func (h *Handler) AddReviewComment(w http.ResponseWriter, r *http.Request) {
	pr, _, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	var req addReviewReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	c, err := h.Store.AddReviewComment(r.Context(), pr.ID, u.ID, req.File, req.Line, req.Side, req.Body)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, httpx.ToReviewDTO(c))
}
