package pipeline

import (
	"context"
	"encoding/json"
	"log/slog"
	"time"

	"github.com/fengwenxuan/forged/internal/depreport"
	"github.com/fengwenxuan/forged/internal/store"
)

func (h *Handler) StartDependencyRescan(ctx context.Context) func() {
	if h.DependencyRescan == nil {
		return func() {}
	}
	ctx, cancel := context.WithCancel(ctx)
	done := make(chan struct{})
	go func() {
		defer close(done)
		ticker := time.NewTicker(2 * time.Second)
		defer ticker.Stop()
		for {
			if err := h.ProcessDependencyRescan(ctx); err != nil && ctx.Err() == nil {
				slog.Warn("dependency advisory rescan", "err", err)
			}
			select {
			case <-ctx.Done():
				return
			case <-ticker.C:
			}
		}
	}()
	return func() {
		cancel()
		<-done
	}
}

func (h *Handler) ProcessDependencyRescan(ctx context.Context) error {
	if h.DependencyRescan == nil {
		return nil
	}
	source := h.DependencyRescan.Source()
	interval := h.DependencyRescanInterval
	claim, err := h.Store.ClaimDependencyRescan(ctx, source, time.Now(), interval)
	if err != nil || claim == nil {
		return err
	}

	var inventory []depreport.Package
	var result depreport.RecheckResult
	if err = json.Unmarshal([]byte(claim.Inventory), &inventory); err == nil {
		scanCtx, cancel := context.WithTimeout(ctx, store.DependencyRescanTimeout)
		result, err = h.DependencyRescan.Recheck(scanCtx, inventory)
		cancel()
	}
	if ctx.Err() != nil {
		releaseCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 2*time.Second)
		defer cancel()
		return h.Store.ReleaseDependencyRescan(releaseCtx, claim)
	}
	now := time.Now()
	if err != nil {
		return h.Store.FailDependencyRescan(ctx, claim, source, now, now.Add(time.Minute))
	}
	return h.Store.CompleteDependencyRescan(ctx, claim, source, now, now.Add(interval), result)
}
