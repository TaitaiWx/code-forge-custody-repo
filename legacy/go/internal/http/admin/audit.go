package admin

import (
	"encoding/csv"
	"encoding/json"
	"net/http"
	"strconv"
	"strings"
	"time"
	"unicode"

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
	exportCSV := q.Get("format") == "csv"
	if exportCSV {
		for _, name := range []string{"action", "target_type", "actor_id", "target_id", "limit", "cursor", "since", "until", "format"} {
			if len(q[name]) > 1 {
				httpx.WriteError(w, http.StatusBadRequest, "duplicate audit filter "+name)
				return
			}
		}
		for _, name := range []string{"actor_id", "target_id", "limit", "cursor"} {
			if value := q.Get(name); value != "" {
				n, err := strconv.ParseInt(value, 10, 64)
				if err != nil || n <= 0 || (name == "limit" && n > 500) {
					httpx.WriteError(w, http.StatusBadRequest, "invalid audit filter "+name)
					return
				}
			}
		}
	}
	f := store.AuditFilter{
		Action:     q.Get("action"),
		ActorID:    int64(httpx.AtoiDefault(q.Get("actor_id"), 0)),
		TargetType: q.Get("target_type"),
		TargetID:   int64(httpx.AtoiDefault(q.Get("target_id"), 0)),
		Limit:      httpx.AtoiDefault(q.Get("limit"), 100),
		Cursor:     int64(httpx.AtoiDefault(q.Get("cursor"), 0)),
	}
	for _, bound := range []struct {
		name   string
		target *time.Time
	}{{"since", &f.Since}, {"until", &f.Until}} {
		if value := q.Get(bound.name); value != "" {
			parsed, err := time.Parse(time.RFC3339, value)
			if err == nil {
				*bound.target = parsed
			} else if exportCSV {
				httpx.WriteError(w, http.StatusBadRequest, "invalid audit filter "+bound.name)
				return
			}
		}
	}
	if exportCSV && !f.Since.IsZero() && !f.Until.IsZero() && f.Until.Before(f.Since) {
		httpx.WriteError(w, http.StatusBadRequest, "audit filter until must be on or after since")
		return
	}
	rows, err := h.Store.ListAuditEvents(r.Context(), f)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.Header().Set("Cache-Control", "private, no-store")
	if exportCSV {
		writeAuditEventsCSV(w, rows)
		return
	}
	if rows == nil {
		rows = []store.AuditEvent{}
	}
	httpx.WriteJSON(w, http.StatusOK, rows)
}

func writeAuditEventsCSV(w http.ResponseWriter, rows []store.AuditEvent) {
	w.Header().Set("Content-Type", "text/csv; charset=utf-8")
	w.Header().Set("Content-Disposition", `attachment; filename="forged-audit-events.csv"`)
	cw := csv.NewWriter(w)
	_ = cw.Write([]string{"id", "ts", "actor_id", "actor_name", "action", "target_type", "target_id", "target_name", "ip", "user_agent", "detail"})
	for _, event := range rows {
		_ = cw.Write([]string{
			strconv.FormatInt(event.ID, 10), event.TS.UTC().Format(time.RFC3339Nano), strconv.FormatInt(event.ActorID, 10),
			textCSV(event.ActorName), textCSV(event.Action), textCSV(event.TargetType), strconv.FormatInt(event.TargetID, 10),
			textCSV(event.TargetName), textCSV(event.IP), textCSV(event.UserAgent), textCSV(event.Detail),
		})
	}
	cw.Flush()
}

// Treat audit text as data when a spreadsheet opens the CSV.
func textCSV(value string) string {
	if content := strings.TrimLeftFunc(value, unicode.IsSpace); content != "" && strings.ContainsRune("=+-@", rune(content[0])) {
		return "'" + value
	}
	return value
}
