package ci

import (
	"context"
	"crypto/rand"
	"log/slog"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

const (
	dispatchLease = 30 * time.Second
	dispatchPoll  = 500 * time.Millisecond
)

func (e *Engine) Start() {
	for i := 0; i < e.workers; i++ {
		e.wg.Add(1)
		go e.dispatchWorker(i)
	}
}

func (e *Engine) Stop() {
	e.stopWorkers()
	e.wg.Wait()
}

// NotifyDispatch shortens the poll delay after a queue-producing transaction.
func (e *Engine) NotifyDispatch() {
	select {
	case e.dispatchWake <- struct{}{}:
	default:
	}
}

// Enqueue schedules a pipeline that was created outside a queue-producing
// transaction. Accepted events are also discovered by the worker poll.
func (e *Engine) Enqueue(id int64) {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if err := e.st.RequestPipelineDispatch(ctx, id); err != nil {
		slog.Error("ci: enqueue pipeline", "pipeline", id, "err", err)
		return
	}
	e.NotifyDispatch()
}

// Cancel records cancellation first, so pending work and commands owned by
// another replica are subject to the same terminal state.
func (e *Engine) Cancel(id int64) error {
	if e.st != nil {
		ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		if err := e.st.CancelPipeline(ctx, id); err != nil {
			return err
		}
	}
	if active, ok := e.cancels.Load(id); ok {
		active.(*pipelineCancellation).cancel()
	}
	return nil
}

func (e *Engine) dispatchWorker(workerID int) {
	defer e.wg.Done()
	ticker := time.NewTicker(dispatchPoll)
	defer ticker.Stop()
	for e.workerCtx.Err() == nil {
		token := rand.Text()
		id, err := e.st.ClaimPipelineDispatch(e.workerCtx, token, time.Now(), dispatchLease)
		if err != nil && e.workerCtx.Err() == nil {
			slog.Error("ci: claim pipeline", "worker", workerID, "err", err)
		}
		if err == nil && id != 0 {
			e.NotifyDispatch()
			e.runDispatchedPipeline(id, token)
			continue
		}
		select {
		case <-e.workerCtx.Done():
			return
		case <-e.dispatchWake:
		case <-ticker.C:
		}
	}
}

type pipelineCancellation struct {
	cancel context.CancelFunc
}

func (e *Engine) runDispatchedPipeline(id int64, token string) {
	ctx, cancel := context.WithCancel(store.WithPipelineDispatch(e.workerCtx, token))
	active := &pipelineCancellation{cancel: cancel}
	e.cancels.Store(id, active)
	renewed := make(chan struct{})
	go func() {
		defer close(renewed)
		ticker := time.NewTicker(5 * time.Second)
		defer ticker.Stop()
		for {
			select {
			case <-ctx.Done():
				return
			case <-ticker.C:
				ok, err := e.st.RenewPipelineDispatch(ctx, id, token, time.Now(), dispatchLease)
				if err != nil && ctx.Err() == nil {
					slog.Error("ci: renew pipeline", "pipeline", id, "err", err)
				}
				if err != nil || !ok {
					cancel()
					return
				}
			}
		}
	}()

	err := e.runPipelineExecution(ctx, id, true)
	interrupted := ctx.Err() != nil
	cancel()
	<-renewed
	e.cancels.CompareAndDelete(id, active)
	writeCtx, done := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
	defer done()
	if err != nil && !interrupted {
		slog.Warn("ci: pipeline failed", "pipeline", id, "err", err)
		if err := e.st.FailPipelineDispatch(writeCtx, id); err != nil {
			slog.Error("ci: save pipeline failure", "pipeline", id, "err", err)
			interrupted = true
		}
	}
	if err := e.st.ReleasePipelineDispatch(writeCtx, id, token, interrupted); err != nil {
		slog.Error("ci: release pipeline", "pipeline", id, "err", err)
	}
}
