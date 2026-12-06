// Package org serves organizations: CRUD, membership, nested subgroups
// and org security policy.
package org

import "github.com/fengwenxuan/forged/internal/http/httpx"

// Handler serves the organization endpoints.
type Handler struct {
	*httpx.Server
}

// New returns a Handler backed by the shared dependency bundle.
func New(s *httpx.Server) *Handler { return &Handler{Server: s} }
