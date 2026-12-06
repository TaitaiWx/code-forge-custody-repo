// Package issue serves issues, labels, milestones, issue boards and
// reactions on issue/PR bodies and comments.
package issue

import "github.com/fengwenxuan/forged/internal/http/httpx"

// Handler serves the issue tracking endpoints.
type Handler struct {
	*httpx.Server
}

// New returns a Handler backed by the shared dependency bundle.
func New(s *httpx.Server) *Handler { return &Handler{Server: s} }
