package main

import (
	"context"
	"log/slog"
	"os"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/ai"
	"github.com/fengwenxuan/forged/internal/store"
)

// makeJobFailureHook builds the OnJobFailure callback the CI engine invokes
// after a job's final status becomes "failure".
//
// Behavior:
//   - If FORGED_AI_AUTO_DIAGNOSE_FAILURES is unset (default), returns nil so
//     the engine doesn't spawn an extra goroutine on every failure.
//   - If set AND the AI provider has a key, runs DiagnosePipeline against the
//     failing job's log tail and persists the result via
//     store.AddPipelineDiagnosis. The UI's pipeline page surfaces it as a
//     sticky banner via GET /repos/{owner}/{name}/pipelines/{id}/diagnoses.
//
// Errors are logged, never returned — auto-diagnose must never block job
// completion or the engine's worker loop.
func makeJobFailureHook(st *store.Store, p *ai.Provider) func(ctx context.Context, pipelineID, jobID int64) {
	if !envFlagOn("FORGED_AI_AUTO_DIAGNOSE_FAILURES") {
		return nil
	}
	if !p.Enabled() {
		// User asked for auto-diagnose but didn't configure AI. Log loudly
		// (once at startup, via this function returning a no-op) so they can
		// fix the config without wondering why nothing happens.
		slog.Warn("FORGED_AI_AUTO_DIAGNOSE_FAILURES=true but AI is disabled (no FORGED_AI_API_KEY)")
		return nil
	}
	slog.Info("AI auto-diagnose: enabled — failed CI jobs will be analyzed automatically")

	return func(ctx context.Context, pipelineID, jobID int64) {
		// Cap the work: a hung upstream model must not pin a goroutine forever
		// or consume the entire artifact log forever.
		dctx, cancel := context.WithTimeout(ctx, 60*time.Second)
		defer cancel()

		// Pull the job's full log via ListJobLogs (fromSeq=0). For most failed
		// jobs this is small (the run failed early); for runaway jobs we cap
		// at 8 KB before sending to the model — diagnosis quality drops
		// quickly past that anyway.
		logs, err := st.ListJobLogs(dctx, jobID, 0)
		if err != nil {
			slog.Info("ai auto-diagnose: list logs failed", "job", jobID, "err", err)
			return
		}
		var b strings.Builder
		for _, l := range logs {
			b.WriteString(l.Line)
			b.WriteByte('\n')
		}
		out := b.String()
		const maxLogChars = 8 * 1024
		if len(out) > maxLogChars {
			// Tail the log — failures are almost always close to the end.
			out = "...[truncated]...\n" + out[len(out)-maxLogChars:]
		}

		summary := "job failed; see logs"
		diag, err := p.DiagnosePipeline(dctx, summary, out)
		if err != nil {
			slog.Info("ai auto-diagnose: model call failed", "job", jobID, "err", err)
			return
		}
		if strings.TrimSpace(diag) == "" {
			return
		}
		jid := jobID
		if _, err := st.AddPipelineDiagnosis(dctx, pipelineID, &jid, diag, p.Model()); err != nil {
			slog.Info("ai auto-diagnose: persist failed", "job", jobID, "err", err)
			return
		}
		slog.Info("ai auto-diagnose: persisted", "pipeline", pipelineID, "job", jobID, "model", p.Model())
	}
}

// envFlagOn matches api_ai_auto.go's lenient parser, kept here as a local copy
// to avoid an http→main import cycle. Empty / "0" / "false" → false; anything
// else → true.
func envFlagOn(name string) bool {
	v := strings.ToLower(strings.TrimSpace(os.Getenv(name)))
	switch v {
	case "", "0", "false", "no", "off":
		return false
	default:
		return true
	}
}
