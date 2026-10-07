package http

import (
	"context"
)

// Lifecycle hooks called by cmd/forged after NewHandler. They forward to the
// domain package that owns the behavior so the binary only depends on the
// root package. (RefreshAfterPush is promoted from the embedded httpx.Server.)

// OnPipelineComplete is the CI engine's pipeline-complete callback; it drives
// auto-merge. See pull.Handler.OnPipelineComplete.
func (h *Handler) OnPipelineComplete(ctx context.Context, pipelineID int64, status string) {
	h.pulls.OnPipelineComplete(ctx, pipelineID, status)
}
