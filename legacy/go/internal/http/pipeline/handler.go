// Package pipeline serves CI/CD: pipelines and job logs, artifacts, the
// build cache, self-hosted runner registration and protocol, manual jobs,
// workflow_dispatch, environments/deployments and CI secrets.
package pipeline

import "github.com/fengwenxuan/forged/internal/http/httpx"

// Handler serves the CI/CD endpoints.
type Handler struct {
	*httpx.Server
}

// New returns a Handler backed by the shared dependency bundle.
func New(s *httpx.Server) *Handler { return &Handler{Server: s} }
