// Package server wires HTTP transport to the insights pipelines.
//
// Endpoints:
//
//	GET  /api/health           — chained: backend status + AI service ping.
//	POST /api/insights         — non-streaming. All three cards or nothing.
//	POST /api/insights/stream  — NDJSON. Emits {project, card×3, done}; the
//	                             frontend renders cards as they arrive so the
//	                             "30 second demo" actually feels progressive.
//	GET  /api/insights/sample  — canned response over the same NDJSON shape.
//	                             Lets the demo run with no GitLab token at all.
package server

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"net/http"
	"os"
	"strings"
	"sync"
	"time"

	"github.com/fengwenxuan/code-forge-demo/code-custody/backend/internal/ai"
	"github.com/fengwenxuan/code-forge-demo/code-custody/backend/internal/gitlab"
	"github.com/fengwenxuan/code-forge-demo/code-custody/backend/internal/insights"
)

type Config struct {
	ListenAddr   string
	AIBaseURL    string
	WebDist      string
	LookbackDays int
}

type Server struct {
	cfg Config
	ai  *ai.Client
	mux *http.ServeMux
}

func New(cfg Config) *Server {
	s := &Server{
		cfg: cfg,
		ai:  ai.NewClient(cfg.AIBaseURL),
		mux: http.NewServeMux(),
	}
	s.routes()
	return s
}

func (s *Server) routes() {
	s.mux.HandleFunc("/api/health", s.handleHealth)
	s.mux.HandleFunc("/api/insights", s.handleInsights)
	s.mux.HandleFunc("/api/insights/stream", s.handleInsightsStream)
	s.mux.HandleFunc("/api/insights/sample", s.handleInsightsSample)

	if s.cfg.WebDist != "" {
		if _, err := os.Stat(s.cfg.WebDist); err == nil {
			fs := http.FileServer(http.Dir(s.cfg.WebDist))
			s.mux.Handle("/", fs)
		} else {
			s.mux.HandleFunc("/", s.handleIndexFallback)
		}
	}
}

func (s *Server) Run(ctx context.Context) error {
	srv := &http.Server{
		Addr:              s.cfg.ListenAddr,
		Handler:           withCORS(s.mux),
		ReadHeaderTimeout: 10 * time.Second,
	}
	go func() {
		<-ctx.Done()
		shutdownCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		_ = srv.Shutdown(shutdownCtx)
	}()
	log.Printf("forge-demo listening on %s", s.cfg.ListenAddr)
	if err := srv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
		return err
	}
	return nil
}

func withCORS(h http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Access-Control-Allow-Origin", "*")
		w.Header().Set("Access-Control-Allow-Methods", "GET,POST,OPTIONS")
		w.Header().Set("Access-Control-Allow-Headers", "Content-Type")
		if r.Method == http.MethodOptions {
			w.WriteHeader(http.StatusNoContent)
			return
		}
		h.ServeHTTP(w, r)
	})
}

// --- request / response shapes ---------------------------------------------

type insightsRequest struct {
	GitLabURL string `json:"gitlab_url"`
	Token     string `json:"token"`
	Project   string `json:"project"`
}

func parseInsights(r *http.Request) (insightsRequest, error) {
	var req insightsRequest
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		return req, fmt.Errorf("invalid json: %w", err)
	}
	req.GitLabURL = strings.TrimSpace(req.GitLabURL)
	req.Token = strings.TrimSpace(req.Token)
	req.Project = strings.TrimSpace(req.Project)
	if req.Token == "" || req.Project == "" {
		return req, fmt.Errorf("token and project are required")
	}
	return req, nil
}

type insightsResponse struct {
	Project     *gitlab.Project        `json:"project,omitempty"`
	GeneratedAt time.Time              `json:"generated_at"`
	CIFailure   insights.CIFailureCard `json:"ci_failure"`
	BlockedPR   insights.BlockedPRCard `json:"blocked_pr"`
	RiskFiles   insights.RiskFilesCard `json:"risk_files"`
}

// --- /api/insights (non-streaming) -----------------------------------------

func (s *Server) handleInsights(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	req, err := parseInsights(r)
	if err != nil {
		writeJSON(w, http.StatusBadRequest, errorBody{Error: err.Error()})
		return
	}
	gl, err := gitlab.NewClient(req.GitLabURL, req.Token)
	if err != nil {
		writeJSON(w, http.StatusBadRequest, errorBody{Error: err.Error()})
		return
	}
	pid := projectIdent(req.Project)
	ctx, cancel := context.WithTimeout(r.Context(), 80*time.Second)
	defer cancel()

	proj, err := gl.GetProject(ctx, pid)
	if err != nil {
		writeJSON(w, http.StatusBadGateway, errorBody{Error: fmt.Sprintf("resolve project: %v", err)})
		return
	}
	deps := insights.Deps{
		GL:          gl,
		AI:          s.ai,
		Lookback:    time.Duration(s.cfg.LookbackDays) * 24 * time.Hour,
		ProjectID:   pid,
		ProjectPath: proj.PathWithNs,
	}

	var (
		wg  sync.WaitGroup
		ciC insights.CIFailureCard
		prC insights.BlockedPRCard
		rfC insights.RiskFilesCard
	)
	wg.Add(3)
	go func() { defer wg.Done(); ciC = insights.RunCIFailureCard(ctx, deps) }()
	go func() { defer wg.Done(); prC = insights.RunBlockedPRCard(ctx, deps) }()
	go func() { defer wg.Done(); rfC = insights.RunRiskFilesCard(ctx, deps) }()
	wg.Wait()

	writeJSON(w, http.StatusOK, insightsResponse{
		Project:     proj,
		GeneratedAt: time.Now(),
		CIFailure:   ciC,
		BlockedPR:   prC,
		RiskFiles:   rfC,
	})
}

// --- /api/insights/stream (NDJSON) -----------------------------------------

func (s *Server) handleInsightsStream(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	req, err := parseInsights(r)
	if err != nil {
		writeJSON(w, http.StatusBadRequest, errorBody{Error: err.Error()})
		return
	}
	gl, err := gitlab.NewClient(req.GitLabURL, req.Token)
	if err != nil {
		writeJSON(w, http.StatusBadRequest, errorBody{Error: err.Error()})
		return
	}

	emit, flush := startNDJSON(w)
	pid := projectIdent(req.Project)
	ctx, cancel := context.WithTimeout(r.Context(), 80*time.Second)
	defer cancel()

	proj, err := gl.GetProject(ctx, pid)
	if err != nil {
		emit("error", errorBody{Error: fmt.Sprintf("resolve project: %v", err)})
		flush()
		return
	}
	emit("project", proj)
	flush()

	deps := insights.Deps{
		GL:          gl,
		AI:          s.ai,
		Lookback:    time.Duration(s.cfg.LookbackDays) * 24 * time.Hour,
		ProjectID:   pid,
		ProjectPath: proj.PathWithNs,
	}

	streamCards(ctx, deps, emit, flush)

	emit("done", map[string]any{"generated_at": time.Now()})
	flush()
}

// streamCards runs the three pipelines concurrently and emits a "card" event
// the moment each one finishes. Order is non-deterministic on purpose — fast
// pipelines (CI failure: ~5s) shouldn't wait on slow ones (risk files: ~25s).
func streamCards(
	ctx context.Context,
	deps insights.Deps,
	emit func(event string, data any),
	flush func(),
) {
	type item struct {
		Kind string
		Data any
	}
	results := make(chan item, 3)
	go func() { results <- item{Kind: "ci_failure", Data: insights.RunCIFailureCard(ctx, deps)} }()
	go func() { results <- item{Kind: "blocked_pr", Data: insights.RunBlockedPRCard(ctx, deps)} }()
	go func() { results <- item{Kind: "risk_files", Data: insights.RunRiskFilesCard(ctx, deps)} }()

	for i := 0; i < 3; i++ {
		select {
		case <-ctx.Done():
			emit("error", errorBody{Error: ctx.Err().Error()})
			flush()
			return
		case it := <-results:
			emit("card", map[string]any{"kind": it.Kind, "data": it.Data})
			flush()
		}
	}
}

// --- /api/insights/sample (canned NDJSON) ----------------------------------

func (s *Server) handleInsightsSample(w http.ResponseWriter, r *http.Request) {
	emit, flush := startNDJSON(w)
	emit("project", sampleProject)
	flush()

	steps := []struct {
		delay time.Duration
		kind  string
		data  any
	}{
		{1500 * time.Millisecond, "ci_failure", sampleCIFailureCard},
		{1500 * time.Millisecond, "blocked_pr", sampleBlockedPRCard},
		{1500 * time.Millisecond, "risk_files", sampleRiskFilesCard},
	}
	for _, st := range steps {
		select {
		case <-r.Context().Done():
			return
		case <-time.After(st.delay):
		}
		emit("card", map[string]any{"kind": st.kind, "data": st.data})
		flush()
	}
	emit("done", map[string]any{"generated_at": time.Now()})
	flush()
}

// --- /api/health -----------------------------------------------------------

type healthBody struct {
	Status    string         `json:"status"`
	AIURL     string         `json:"ai_url"`
	Timestamp time.Time      `json:"timestamp"`
	AI        *ai.HealthInfo `json:"ai,omitempty"`
	AIError   string         `json:"ai_error,omitempty"`
}

func (s *Server) handleHealth(w http.ResponseWriter, r *http.Request) {
	ctx, cancel := context.WithTimeout(r.Context(), 5*time.Second)
	defer cancel()

	body := healthBody{
		Status:    "ok",
		AIURL:     s.cfg.AIBaseURL,
		Timestamp: time.Now(),
	}
	if hi, err := s.ai.Health(ctx); err != nil {
		body.Status = "degraded"
		body.AIError = err.Error()
	} else {
		body.AI = hi
	}
	writeJSON(w, http.StatusOK, body)
}

// --- /index fallback -------------------------------------------------------

func (s *Server) handleIndexFallback(w http.ResponseWriter, r *http.Request) {
	if r.URL.Path != "/" {
		http.NotFound(w, r)
		return
	}
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	_, _ = w.Write([]byte(`<!doctype html><meta charset=utf-8>
<title>code-forge demo</title>
<style>body{font:14px/1.5 ui-sans-serif,system-ui;color:#111;max-width:680px;margin:80px auto;padding:0 24px}</style>
<h1>code-forge demo backend</h1>
<p>The frontend is not built yet. From <code>code-custody/front/</code> run <code>npm install &amp;&amp; npm run build</code>.</p>
<p>Backend health: <a href="/api/health">/api/health</a></p>
<p>Sample data (NDJSON): <a href="/api/insights/sample">/api/insights/sample</a></p>`))
}

// --- helpers ---------------------------------------------------------------

type errorBody struct {
	Error string `json:"error"`
}

func writeJSON(w http.ResponseWriter, status int, body any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
}

// startNDJSON sets headers and returns an emit/flush pair. emit writes one
// JSON object per call as a single line; flush pushes bytes to the client so
// each event reaches the browser as it happens (otherwise Go buffers chunks).
//
// The "X-Accel-Buffering: no" header tells nginx, if proxying, to also flush.
func startNDJSON(w http.ResponseWriter) (
	emit func(event string, data any),
	flush func(),
) {
	w.Header().Set("Content-Type", "application/x-ndjson; charset=utf-8")
	w.Header().Set("Cache-Control", "no-cache, no-transform")
	w.Header().Set("X-Accel-Buffering", "no")
	w.WriteHeader(http.StatusOK)

	enc := json.NewEncoder(w)
	flusher, _ := w.(http.Flusher)

	emit = func(event string, data any) {
		_ = enc.Encode(map[string]any{"event": event, "data": data})
	}
	flush = func() {
		if flusher != nil {
			flusher.Flush()
		}
	}
	return emit, flush
}

// projectIdent passes numeric IDs through as int and everything else as the
// "namespace/path" string form go-gitlab accepts.
func projectIdent(s string) any {
	var n int
	if _, err := fmt.Sscanf(s, "%d", &n); err == nil && fmt.Sprintf("%d", n) == s {
		return n
	}
	return s
}
