package http

import (
	"net/http"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// /api/topics/popular — public list for explore/search.
func (h *Handler) handlePopularTopics(w http.ResponseWriter, r *http.Request) {
	limit := httpx.AtoiDefault(r.URL.Query().Get("limit"), 30)
	out, err := h.Store.PopularTopics(r.Context(), limit)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if out == nil {
		out = []store.TopicCount{}
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

// /api/topics/{topic} — list public repos by topic.
func (h *Handler) handleReposByTopic(w http.ResponseWriter, r *http.Request) {
	topic := chi.URLParam(r, "topic")
	limit := httpx.AtoiDefault(r.URL.Query().Get("limit"), 50)
	repos, err := h.Store.ListReposByTopic(r.Context(), topic, limit)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]map[string]any, 0, len(repos))
	for _, r := range repos {
		out = append(out, map[string]any{
			"id": r.ID, "owner": r.OwnerUsername, "name": r.Name,
			"description": r.Description, "updated_at": r.UpdatedAt,
		})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

// =============================================================================
// Global activity timeline
// =============================================================================

func (h *Handler) handleGlobalActivity(w http.ResponseWriter, r *http.Request) {
	limit := httpx.AtoiDefault(r.URL.Query().Get("limit"), 50)
	rows, err := h.Store.ListGlobalActivity(r.Context(), limit)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if rows == nil {
		rows = []store.GlobalActivityRow{}
	}
	httpx.WriteJSON(w, http.StatusOK, rows)
}

// =============================================================================
// Audit log (admin-only viewer)
// =============================================================================

func (h *Handler) handleListAuditEvents(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	q := r.URL.Query()
	f := store.AuditFilter{
		Action:     q.Get("action"),
		ActorID:    int64(httpx.AtoiDefault(q.Get("actor_id"), 0)),
		TargetType: q.Get("target_type"),
		TargetID:   int64(httpx.AtoiDefault(q.Get("target_id"), 0)),
		Limit:      httpx.AtoiDefault(q.Get("limit"), 100),
		Cursor:     int64(httpx.AtoiDefault(q.Get("cursor"), 0)),
	}
	if v := q.Get("since"); v != "" {
		if t, err := time.Parse(time.RFC3339, v); err == nil {
			f.Since = t
		}
	}
	if v := q.Get("until"); v != "" {
		if t, err := time.Parse(time.RFC3339, v); err == nil {
			f.Until = t
		}
	}
	rows, err := h.Store.ListAuditEvents(r.Context(), f)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if rows == nil {
		rows = []store.AuditEvent{}
	}
	httpx.WriteJSON(w, http.StatusOK, rows)
}
