// Package aiapi serves the AI-native endpoints: PR review and nudges, risk
// files, code explanation, commit messages, pipeline failure diagnosis,
// semantic search and indexing, codebase Q&A and workflow bootstrapping.
package aiapi

import "github.com/fengwenxuan/forged/internal/http/httpx"

// Handler serves the AI endpoints.
type Handler struct {
	*httpx.Server
}

// New returns a Handler backed by the shared dependency bundle.
func New(s *httpx.Server) *Handler { return &Handler{Server: s} }
