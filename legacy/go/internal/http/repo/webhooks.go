package repo

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// ---------- Webhook deliveries ----------

type deliveryDTO struct {
	ID         int64  `json:"id"`
	Event      string `json:"event"`
	Status     string `json:"status"`
	Attempts   int    `json:"attempts"`
	AttemptMax int    `json:"attempt_max"`
	LastStatus int    `json:"last_status"`
	LastError  string `json:"last_error"`
	NextRunAt  string `json:"next_run_at"`
	CreatedAt  string `json:"created_at"`
	FinishedAt string `json:"finished_at,omitempty"`
}

func (h *Handler) ListDeliveries(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true) // requires write to see
	if !ok {
		return
	}
	idStr := chi.URLParam(r, "id")
	id, _ := strconv.ParseInt(idStr, 10, 64)
	if id == 0 {
		httpx.WriteError(w, http.StatusBadRequest, "bad webhook id")
		return
	}
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	if limit <= 0 || limit > 100 {
		limit = 30
	}
	rows, err := h.Store.ListDeliveriesForWebhook(r.Context(), repo.ID, id, limit)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]deliveryDTO, 0, len(rows))
	for _, d := range rows {
		dto := deliveryDTO{
			ID: d.ID, Event: d.Event, Status: d.Status,
			Attempts: d.Attempts, AttemptMax: d.AttemptMax,
			LastStatus: d.LastStatus, LastError: d.LastError,
			NextRunAt: d.NextRunAt.Format(time.RFC3339),
			CreatedAt: d.CreatedAt.Format(time.RFC3339),
		}
		if d.FinishedAt != nil {
			dto.FinishedAt = d.FinishedAt.Format(time.RFC3339)
		}
		out = append(out, dto)
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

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

func (h *Handler) ListWebhooks(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepoCtx(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	hooks, err := h.Store.ListWebhooks(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]webhookDTO, 0, len(hooks))
	for _, h := range hooks {
		out = append(out, toWebhookDTO(h))
	}
	httpx.WriteJSON(w, http.StatusOK, out)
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

func (h *Handler) CreateWebhook(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepoCtx(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	var req createWebhookReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.URL == "" {
		httpx.WriteError(w, http.StatusBadRequest, "url required")
		return
	}
	id, err := h.Store.CreateWebhook(r.Context(), repo.ID, req.URL, req.Secret, req.EventsString(), req.Transformer)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "webhook.create", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"id": id, "url": req.URL, "events": req.EventsString()})
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id})
}

func (h *Handler) DeleteWebhook(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepoCtx(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	if err := h.Store.DeleteWebhook(r.Context(), repo.ID, id); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "webhook.delete", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"id": id})
	w.WriteHeader(http.StatusNoContent)
}
