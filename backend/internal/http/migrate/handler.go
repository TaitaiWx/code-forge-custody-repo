// Package migrate serves repository imports: single git-URL imports and
// bulk GitHub org/user imports.
package migrate

import "github.com/fengwenxuan/forged/internal/http/httpx"

// Handler serves the import endpoints.
type Handler struct {
	*httpx.Server
}

// New returns a Handler backed by the shared dependency bundle.
func New(s *httpx.Server) *Handler { return &Handler{Server: s} }
