// Package githttp serves git's smart-HTTP transport (info/refs,
// upload-pack, receive-pack), the Git LFS batch API, source-archive
// downloads, and the token-authenticated pre-receive check-push callback.
package githttp

import "github.com/fengwenxuan/forged/internal/http/httpx"

// Handler serves the git transport endpoints.
type Handler struct {
	*httpx.Server
}

// New returns a Handler backed by the shared dependency bundle.
func New(s *httpx.Server) *Handler { return &Handler{Server: s} }
