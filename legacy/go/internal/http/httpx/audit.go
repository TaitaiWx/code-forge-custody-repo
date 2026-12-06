package httpx

import (
	"context"
	"encoding/json"
	"net/http"
	"time"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/store"
)

// Audit is a convenience helper used across handlers to record an event.
// Records to the local audit_events table AND fans out to configured sinks
// (file / syslog / webhook) via auditSink. Both are best-effort; never blocks.
func (h *Server) Audit(r *http.Request, action, targetType string, targetID int64, targetName string, detail map[string]any) {
	ev := AuditEventFromRequest(r, action, targetType, targetID, targetName)
	if detail != nil {
		if b, err := json.Marshal(detail); err == nil {
			ev.Detail = string(b)
		}
	}
	h.recordAudit(r.Context(), ev)
}

// AuditEventFromRequest captures request metadata for an audit event, including
// events committed with the action they describe.
func AuditEventFromRequest(r *http.Request, action, targetType string, targetID int64, targetName string) store.AuditEvent {
	u := auth.FromContext(r.Context())
	var actorID int64
	var actorName string
	if u != nil {
		actorID = u.ID
		actorName = u.Username
	}
	return store.AuditEvent{
		TS:      time.Now().UTC(),
		ActorID: actorID, ActorName: actorName,
		Action:     action,
		TargetType: targetType, TargetID: targetID, TargetName: targetName,
		IP: ClientIP(r), UserAgent: r.UserAgent(),
	}
}

func (h *Server) recordAudit(ctx context.Context, ev store.AuditEvent) {
	h.Store.RecordAudit(ctx, ev)
	h.EmitAuditEvent(ev)
}

// EmitAuditEvent forwards a recorded event to the configured sinks.
func (h *Server) EmitAuditEvent(ev store.AuditEvent) {
	if h.AuditSink != nil && ev.Action != "" {
		h.AuditSink.Emit(ev)
	}
}
