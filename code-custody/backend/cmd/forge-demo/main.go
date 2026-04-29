// forge-demo is the orchestrator binary for the 30-second demo (claude.md §5).
// It reads config from env, starts the HTTP server, and proxies insight
// requests to the standalone Python AI service.
//
// Run order from repo root:
//
//	cd ai-service && uvicorn main:app --port 8081 &
//	cd code-custody/backend && go run ./cmd/forge-demo
package main

import (
	"context"
	"log"
	"os"
	"os/signal"
	"strconv"
	"syscall"

	"github.com/fengwenxuan/code-forge-demo/code-custody/backend/internal/server"
)

func main() {
	cfg := server.Config{
		ListenAddr:   envOr("FORGE_LISTEN_ADDR", ":8080"),
		AIBaseURL:    envOr("FORGE_AI_URL", "http://localhost:8081"),
		WebDist:      envOr("FORGE_WEB_DIST", "../front/dist"),
		LookbackDays: envInt("FORGE_INSIGHT_LOOKBACK_DAYS", 90),
	}
	srv := server.New(cfg)

	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()

	if err := srv.Run(ctx); err != nil {
		log.Fatalf("server: %v", err)
	}
}

func envOr(k, def string) string {
	if v, ok := os.LookupEnv(k); ok && v != "" {
		return v
	}
	return def
}

func envInt(k string, def int) int {
	if v := os.Getenv(k); v != "" {
		if n, err := strconv.Atoi(v); err == nil {
			return n
		}
	}
	return def
}
