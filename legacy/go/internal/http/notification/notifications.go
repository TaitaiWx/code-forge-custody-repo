package notification

import (
	"net/http"
	"strconv"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// --- Watch + Notifications ---

func (h *Handler) WatchStatus(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	uid := int64(0)
	if u != nil {
		uid = u.ID
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"watching": h.Store.IsWatching(r.Context(), uid, repo.ID)})
}

func (h *Handler) Watch(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if err := h.Store.Watch(r.Context(), u.ID, repo.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"watching": true})
}

func (h *Handler) Unwatch(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if err := h.Store.Unwatch(r.Context(), u.ID, repo.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"watching": false})
}

func (h *Handler) ListNotifications(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	unreadOnly := r.URL.Query().Get("unread") == "1"
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	ns, err := h.Store.ListNotifications(r.Context(), u.ID, unreadOnly, limit)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]map[string]any, 0, len(ns))
	for _, n := range ns {
		row := map[string]any{
			"id": n.ID, "kind": n.Kind, "summary": n.Summary, "url": n.URL,
			"created_at": n.CreatedAt.Format("2006-01-02T15:04:05Z"),
			"read_at":    nil,
		}
		if n.ReadAt != nil {
			row["read_at"] = n.ReadAt.Format("2006-01-02T15:04:05Z")
		}
		if n.RepoID != nil {
			row["repo_id"] = *n.RepoID
		}
		out = append(out, row)
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) UnreadCount(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"unread": h.Store.UnreadNotificationCount(r.Context(), u.ID)})
}

func (h *Handler) MarkRead(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	if err := h.Store.MarkNotificationRead(r.Context(), u.ID, id); err != nil {
		httpx.WriteError(w, http.StatusNotFound, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) MarkAllRead(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if err := h.Store.MarkAllNotificationsRead(r.Context(), u.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}
