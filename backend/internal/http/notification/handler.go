// Package notification serves repository watching, the notification inbox
// and per-user notification preferences.
package notification

import "github.com/fengwenxuan/forged/internal/http/httpx"

// Handler serves the notification endpoints.
type Handler struct {
	*httpx.Server
}

// New returns a Handler backed by the shared dependency bundle.
func New(s *httpx.Server) *Handler { return &Handler{Server: s} }
