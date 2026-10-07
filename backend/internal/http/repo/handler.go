// Package repo serves the repository REST API: CRUD and settings, code
// browsing (tree/blob/commits/blame/compare), web file edits, releases and
// assets, forks, wiki, branch protection, collaborators, webhooks, stars,
// topics/license/contributors metadata, templates, insights and transfer.
package repo

import "github.com/fengwenxuan/forged/internal/http/httpx"

// Handler serves the repository endpoints.
type Handler struct {
	*httpx.Server
}

// New returns a Handler backed by the shared dependency bundle.
func New(s *httpx.Server) *Handler { return &Handler{Server: s} }
