// Package admin serves site administration: first-run setup, users,
// site settings, SSO providers, threshold alerts, audit log and sinks,
// storage/trash/quotas, maintenance mode and the system console (stats,
// logs, backups).
package admin

import "github.com/fengwenxuan/forged/internal/http/httpx"

// Handler serves the site administration endpoints.
type Handler struct {
	*httpx.Server
}

// New returns a Handler backed by the shared dependency bundle.
func New(s *httpx.Server) *Handler { return &Handler{Server: s} }
