// Package pipeline serves CI/CD: pipelines and job logs, artifacts, the
// build cache, self-hosted runner registration and protocol, manual jobs,
// workflow_dispatch, environments/deployments and CI secrets.
package pipeline

import (
	"sync"

	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// Handler serves the CI/CD endpoints.
type Handler struct {
	*httpx.Server

	// runnerJobTokens maps jobID → one-shot token issued at POST /claim and
	// required by POST /jobs/{id}/log + /status. In-memory only — on forged
	// restart, runners holding live jobs MUST re-claim. That's intentional:
	// a runner orphaned by a crash can't keep pushing stale logs after the
	// server has lost track of its claim.
	runnerJobTokens sync.Map // map[int64]string
}

// New returns a Handler backed by the shared dependency bundle.
func New(s *httpx.Server) *Handler { return &Handler{Server: s} }
