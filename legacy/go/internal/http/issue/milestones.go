package issue

import (
	"encoding/json"
	"net/http"
	"time"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- Milestones ---

type milestoneDTO struct {
	ID          int64   `json:"id"`
	Title       string  `json:"title"`
	Description string  `json:"description"`
	State       string  `json:"state"`
	DueAt       *string `json:"due_at,omitempty"`
	CreatedAt   string  `json:"created_at"`
}

func toMilestoneDTO(m *store.Milestone) milestoneDTO {
	d := milestoneDTO{
		ID: m.ID, Title: m.Title, Description: m.Description, State: m.State,
		CreatedAt: m.CreatedAt.Format("2006-01-02T15:04:05Z"),
	}
	if m.DueAt != nil {
		s := m.DueAt.Format("2006-01-02T15:04:05Z")
		d.DueAt = &s
	}
	return d
}

func (h *Handler) ListMilestones(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	state := r.URL.Query().Get("state")
	ms, err := h.Store.ListMilestones(r.Context(), repo.ID, state)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]milestoneDTO, 0, len(ms))
	for _, m := range ms {
		out = append(out, toMilestoneDTO(m))
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type createMilestoneReq struct {
	Title       string `json:"title"`
	Description string `json:"description"`
	DueAt       string `json:"due_at"` // RFC3339 or empty
}

func (h *Handler) CreateMilestone(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	var req createMilestoneReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	var dueAt *time.Time
	if req.DueAt != "" {
		if t, err := time.Parse(time.RFC3339, req.DueAt); err == nil {
			dueAt = &t
		}
	}
	id, err := h.Store.CreateMilestone(r.Context(), repo.ID, req.Title, req.Description, dueAt)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id})
}
