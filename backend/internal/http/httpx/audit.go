package httpx

import (
	"encoding/json"
	"net/http"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/store"
)

// Audit is a convenience helper used across handlers to record an event.
// Records to the local audit_events table AND fans out to configured sinks
// (file / syslog / webhook) via auditSink. Both are best-effort; never blocks.
func (h *Server) Audit(r *http.Request, action, targetType string, targetID int64, targetName string, detail map[string]any) {
	u := auth.FromContext(r.Context())
	var actorID int64
	var actorName string
	if u != nil {
		actorID = u.ID
		actorName = u.Username
	}
	var detailJSON string
	if detail != nil {
		if b, err := json.Marshal(detail); err == nil {
			detailJSON = string(b)
		}
	}
	ev := store.AuditEvent{
		TS:      time.Now().UTC(),
		ActorID: actorID, ActorName: actorName,
		Action:     action,
		TargetType: targetType, TargetID: targetID, TargetName: targetName,
		IP: clientIPSafe(r), UserAgent: r.UserAgent(),
		Detail: detailJSON,
	}
	h.Store.RecordAudit(r.Context(), ev)
	if h.AuditSink != nil {
		h.AuditSink.Emit(ev)
	}
}

func clientIPSafe(r *http.Request) string {
	if ip := r.Header.Get("X-Forwarded-For"); ip != "" {
		if i := strings.Index(ip, ","); i >= 0 {
			ip = ip[:i]
		}
		return strings.TrimSpace(ip)
	}
	return strings.SplitN(r.RemoteAddr, ":", 2)[0]
}
