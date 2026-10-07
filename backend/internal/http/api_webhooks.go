package http

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/store"
)

type webhookDTO struct {
	ID          int64   `json:"id"`
	URL         string  `json:"url"`
	Events      string  `json:"events"`
	Active      bool    `json:"active"`
	CreatedAt   string  `json:"created_at"`
	LastStatus  int     `json:"last_status"`
	LastAt      *string `json:"last_at,omitempty"`
	Transformer string  `json:"transformer"`
}

func toWebhookDTO(w *store.Webhook) webhookDTO {
	d := webhookDTO{
		ID: w.ID, URL: w.URL, Events: w.Events, Active: w.Active,
		CreatedAt:   w.CreatedAt.Format("2006-01-02T15:04:05Z"),
		LastStatus:  w.LastStatus,
		Transformer: w.Transformer,
	}
	if w.LastAt != nil {
		s := w.LastAt.Format("2006-01-02T15:04:05Z")
		d.LastAt = &s
	}
	return d
}

func (h *Handler) handleListWebhooks(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanAdminRepo(repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	hooks, err := h.store.ListWebhooks(r.Context(), repo.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]webhookDTO, 0, len(hooks))
	for _, h := range hooks {
		out = append(out, toWebhookDTO(h))
	}
	writeJSON(w, http.StatusOK, out)
}

// createWebhookReq accepts `events` as either a comma-string ("push,pull_request")
// or an array (["push","pull_request"]). The array form is the GitHub default
// and what most CI tooling produces.
type createWebhookReq struct {
	URL         string          `json:"url"`
	Secret      string          `json:"secret"`
	Events      json.RawMessage `json:"events"`
	Transformer string          `json:"transformer"` // raw | slack | dingtalk | feishu
}

func (r createWebhookReq) EventsString() string {
	s := strings.TrimSpace(string(r.Events))
	if s == "" || s == "null" {
		return ""
	}
	if s[0] == '[' {
		var arr []string
		if err := json.Unmarshal(r.Events, &arr); err == nil {
			return strings.Join(arr, ",")
		}
	}
	var str string
	if err := json.Unmarshal(r.Events, &str); err == nil {
		return str
	}
	return ""
}

func (h *Handler) handleCreateWebhook(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanAdminRepo(repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	var req createWebhookReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.URL == "" {
		writeError(w, http.StatusBadRequest, "url required")
		return
	}
	id, err := h.store.CreateWebhook(r.Context(), repo.ID, req.URL, req.Secret, req.EventsString(), req.Transformer)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.audit(r, "webhook.create", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"id": id, "url": req.URL, "events": req.EventsString()})
	writeJSON(w, http.StatusCreated, map[string]any{"id": id})
}

func (h *Handler) handleDeleteWebhook(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanAdminRepo(repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid id")
		return
	}
	if err := h.store.DeleteWebhook(r.Context(), repo.ID, id); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			writeError(w, http.StatusNotFound, "not found")
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.audit(r, "webhook.delete", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"id": id})
	w.WriteHeader(http.StatusNoContent)
}
