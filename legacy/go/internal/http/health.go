package http

import (
	"context"
	"errors"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"time"

	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/version"
)

// --- Health ---

func (h *Handler) handleHealth(w http.ResponseWriter, r *http.Request) {
	dbErr := h.checkDatabase(r.Context())
	status := "ok"
	if dbErr != nil {
		status = "degraded"
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"status":      status,
		"db":          dbErr == nil,
		"version":     version.Version,
		"go_version":  runtime.Version(),
		"goroutines":  runtime.NumGoroutine(),
		"num_cpu":     runtime.NumCPU(),
		"git_present": gitBinaryPresent(),
	})
}

func (h *Handler) checkDatabase(ctx context.Context) error {
	ctx, cancel := context.WithTimeout(ctx, 3*time.Second)
	defer cancel()
	return h.Store.CheckDatabaseReady(ctx)
}

func gitBinaryPresent() bool {
	_, err := exec.LookPath("git")
	return err == nil
}

// /healthz is the k8s-style "is the process alive" probe. It must NEVER fail
// for transient reasons — only when the process is so broken it should be
// restarted. Returns 200 + "ok" body. Cheap (no DB query).
func (h *Handler) handleLivez(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "text/plain; charset=utf-8")
	w.WriteHeader(http.StatusOK)
	_, _ = w.Write([]byte("ok\n"))
}

// /readyz is "can serve traffic right now" — k8s removes the pod from
// load-balancer when this fails. Checks database, data directory, and Git tooling.
// Returns 200 + JSON on success, 503 + JSON on any failure.
func (h *Handler) handleReadyz(w http.ResponseWriter, r *http.Request) {
	checks := map[string]any{}
	ok := true
	if err := h.checkDatabase(r.Context()); err != nil {
		checks["db"] = "fail: unavailable"
		if errors.Is(err, store.ErrPostgresReadOnly) {
			checks["db"] = "fail: read-only"
		}
		ok = false
	} else {
		checks["db"] = "ok"
	}
	for _, name := range []string{"git", "curl"} {
		key := name + "_cli"
		if _, err := exec.LookPath(name); err != nil {
			checks[key] = "fail: not in PATH"
			ok = false
		} else {
			checks[key] = "ok"
		}
	}
	if h.PushJournal != nil {
		if err := h.PushJournal.CheckWritable(); err != nil {
			checks["git_push_journal"] = "fail: unavailable"
			ok = false
		} else {
			checks["git_push_journal"] = "ok"
		}
	}
	if h.DataDir != "" {
		// Touch a probe file to verify writability.
		probe := filepath.Join(h.DataDir, ".readyz_probe")
		if err := os.WriteFile(probe, []byte{}, 0o600); err != nil {
			checks["data_dir_writable"] = "fail: " + err.Error()
			ok = false
		} else {
			_ = os.Remove(probe)
			checks["data_dir_writable"] = "ok"
		}
	}
	status := http.StatusOK
	if !ok {
		status = http.StatusServiceUnavailable
	}
	httpx.WriteJSON(w, status, map[string]any{
		"status": ternary(ok, "ready", "not ready"),
		"checks": checks,
	})
}

func ternary(b bool, a, c string) string {
	if b {
		return a
	}
	return c
}
