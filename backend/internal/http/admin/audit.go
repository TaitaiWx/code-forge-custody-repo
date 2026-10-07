package admin

import (
	"encoding/csv"
	"encoding/json"
	"net/http"
	"strconv"
	"time"

	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- Audit log CSV export ---

func (h *Handler) AuditExport(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	acts, err := h.Store.ExportActivity(r.Context(), nil)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.Header().Set("Content-Type", "text/csv; charset=utf-8")
	w.Header().Set("Content-Disposition", `attachment; filename="forged-audit.csv"`)
	cw := csv.NewWriter(w)
	_ = cw.Write([]string{"id", "created_at", "actor", "kind", "repo_id", "payload_json"})
	for _, a := range acts {
		repoIDStr := ""
		if a.RepoID != nil {
			repoIDStr = strconv.FormatInt(*a.RepoID, 10)
		}
		payload, _ := json.Marshal(a.Payload)
		_ = cw.Write([]string{
			strconv.FormatInt(a.ID, 10),
			a.CreatedAt.Format("2006-01-02T15:04:05Z"),
			a.ActorName,
			a.Kind,
			repoIDStr,
			string(payload),
		})
	}
	cw.Flush()
}

// =============================================================================
// Audit log (admin-only viewer)
// =============================================================================

func (h *Handler) ListAuditEvents(w http.ResponseWriter, r *http.Request) {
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
