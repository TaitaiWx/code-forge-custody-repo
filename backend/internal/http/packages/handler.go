// Package packages serves the package registries (Docker/OCI, npm, Maven,
// PyPI), registry tokens and the package browsing API.
package packages

import "github.com/fengwenxuan/forged/internal/http/httpx"

// Handler serves the package registry endpoints.
type Handler struct {
	*httpx.Server
}

// New returns a Handler backed by the shared dependency bundle.
func New(s *httpx.Server) *Handler { return &Handler{Server: s} }
