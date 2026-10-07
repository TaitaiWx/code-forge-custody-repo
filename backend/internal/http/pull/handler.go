// Package pull serves pull requests: listing/creation/merge actions,
// comments, batch reviews and inline review threads, reviewers, the merge
// gate, auto-merge, suggestion apply, cross-fork PRs, draft toggling and the
// optional automatic AI review on open.
package pull

import "github.com/fengwenxuan/forged/internal/http/httpx"

// Handler serves the pull request endpoints.
type Handler struct {
	*httpx.Server
}

// New returns a Handler backed by the shared dependency bundle.
func New(s *httpx.Server) *Handler { return &Handler{Server: s} }
