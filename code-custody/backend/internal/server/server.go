// Package server wires HTTP transport to the insights pipelines.
//
// The single useful endpoint is POST /api/insights — given a GitLab base URL,
// a read-only token, and a project ID/path, it runs the three insight
// pipelines in parallel and returns a single JSON envelope. The frontend
// renders three cards from that response.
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

// --- handlers ---------------------------------------------------------------

type insightsRequest struct {
	GitLabURL string `json:"gitlab_url"`
	Token     string `json:"token"`
	Project   string `json:"project"`
}

type insightsResponse struct {
	Project    *gitlab.Project          `json:"project,omitempty"`
	GeneratedAt time.Time               `json:"generated_at"`
	CIFailure  insights.CIFailureCard   `json:"ci_failure"`
	BlockedPR  insights.BlockedPRCard   `json:"blocked_pr"`
	RiskFiles  insights.RiskFilesCard   `json:"risk_files"`
}

func (s *Server) handleInsights(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	var req insightsRequest
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeJSON(w, http.StatusBadRequest, errorBody{Error: "invalid json: " + err.Error()})
		return
	}
	req.GitLabURL = strings.TrimSpace(req.GitLabURL)
	req.Token = strings.TrimSpace(req.Token)
	req.Project = strings.TrimSpace(req.Project)
	if req.Token == "" || req.Project == "" {
		writeJSON(w, http.StatusBadRequest, errorBody{Error: "token and project are required"})
		return
	}

	gl, err := gitlab.NewClient(req.GitLabURL, req.Token)
	if err != nil {
		writeJSON(w, http.StatusBadRequest, errorBody{Error: err.Error()})
		return
	}

	// Resolve project metadata up front so the UI gets a header even before
	// the slower pipelines finish. We accept either numeric ID or path.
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
		wg   sync.WaitGroup
		ciC  insights.CIFailureCard
		prC  insights.BlockedPRCard
		rfC  insights.RiskFilesCard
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

func (s *Server) handleHealth(w http.ResponseWriter, r *http.Request) {
	writeJSON(w, http.StatusOK, map[string]any{
		"status":    "ok",
		"ai_url":    s.cfg.AIBaseURL,
		"timestamp": time.Now(),
	})
}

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
<p>The frontend is not built yet. From <code>web/</code> run <code>npm install &amp;&amp; npm run build</code>.</p>
<p>Backend health: <a href="/api/health">/api/health</a></p>`))
}

// --- helpers ----------------------------------------------------------------

type errorBody struct {
	Error string `json:"error"`
}

func writeJSON(w http.ResponseWriter, status int, body any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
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
