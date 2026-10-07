// Package explore serves cross-repository discovery: the discover feed,
// code and entity search, user profiles and autocomplete, topics, the
// global activity feed and the MCP endpoint.
package explore

import "github.com/fengwenxuan/forged/internal/http/httpx"

// Handler serves the discovery endpoints.
type Handler struct {
	*httpx.Server
}

// New returns a Handler backed by the shared dependency bundle.
func New(s *httpx.Server) *Handler { return &Handler{Server: s} }
