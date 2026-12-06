package admin

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"os"
	"strconv"
	"strings"
	"syscall"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// =============================================================================
// Threshold-based alerts.
//
//   GET    /api/admin/alerts            — list configured alerts
//   POST   /api/admin/alerts            — create or update (by name)
//   DELETE /api/admin/alerts/{id}       — remove
//   POST   /api/admin/alerts/{id}/test  — manually fire the alert (validates webhook)
//
// A goroutine started by Handler.StartAlerts evaluates each alert every 30s.
// On a state transition (ok→firing or firing→ok) it POSTs the configured
// webhook with a JSON payload (raw) or Slack-format text (transformer=slack).
// =============================================================================

type alertReq struct {
	Name        string  `json:"name"`
	Metric      string  `json:"metric"`
	Op          string  `json:"op"`
	Threshold   float64 `json:"threshold"`
	WebhookURL  string  `json:"webhook_url"`
	Transformer string  `json:"transformer"`
	Enabled     *bool   `json:"enabled"`
}

func (h *Handler) ListAlerts(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil || !u.IsAdmin {
		httpx.WriteError(w, http.StatusForbidden, "admin only")
		return
	}
	out, err := h.Store.ListAlerts(r.Context())
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) UpsertAlert(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil || !u.IsAdmin {
		httpx.WriteError(w, http.StatusForbidden, "admin only")
		return
	}
	var req alertReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	enabled := true
	if req.Enabled != nil {
		enabled = *req.Enabled
	}
	id, err := h.Store.UpsertAlert(r.Context(), store.Alert{
		Name:        strings.TrimSpace(req.Name),
		Metric:      req.Metric,
		Op:          req.Op,
		Threshold:   req.Threshold,
		WebhookURL:  strings.TrimSpace(req.WebhookURL),
		Transformer: req.Transformer,
		Enabled:     enabled,
	})
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	h.Audit(r, "alert.upsert", "system", 0, req.Name, map[string]any{"id": id, "metric": req.Metric, "threshold": req.Threshold})
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"id": id})
}

func (h *Handler) DeleteAlert(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil || !u.IsAdmin {
		httpx.WriteError(w, http.StatusForbidden, "admin only")
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "bad id")
		return
	}
	if err := h.Store.DeleteAlert(r.Context(), id); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "alert.delete", "system", 0, strconv.FormatInt(id, 10), nil)
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) TestAlert(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil || !u.IsAdmin {
		httpx.WriteError(w, http.StatusForbidden, "admin only")
		return
	}
	if rustAlertDeliveryRequired() {
		httpx.WriteError(w, http.StatusServiceUnavailable, "use the Rust alert endpoint for public-only delivery")
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "bad id")
		return
	}
	a, err := h.Store.GetAlert(r.Context(), id)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "not found")
		return
	}
	if err := h.fireAlertWebhook(*a, a.LastValue, "test"); err != nil {
		httpx.WriteError(w, http.StatusBadGateway, "webhook delivery failed: "+err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]string{"status": "delivered"})
}

// StartAlerts launches the background evaluator. Runs until ctx is canceled.
// Period is short enough that an admin tweaking thresholds sees behavior change
// within ~30s, but slow enough not to dominate metrics-collection cost.
func (h *Handler) StartAlerts(ctx context.Context) {
	if rustAlertDeliveryRequired() {
		return
	}
	go func() {
		t := time.NewTicker(30 * time.Second)
		defer t.Stop()
		// First evaluation 5s after boot — catch already-bad state without
		// waiting a full tick.
		first := time.NewTimer(5 * time.Second)
		defer first.Stop()
		for {
			select {
			case <-ctx.Done():
				return
			case <-first.C:
				h.evaluateAlertsOnce(ctx)
			case <-t.C:
				h.evaluateAlertsOnce(ctx)
			}
		}
	}()
}

func rustAlertDeliveryRequired() bool {
	value := os.Getenv("FORGED_WEBHOOK_PUBLIC_ONLY")
	return value == "true" || value == "1"
}

func (h *Handler) evaluateAlertsOnce(ctx context.Context) {
	legacy, err := h.Store.LegacyAlertEvaluator(ctx)
	if err != nil {
		slog.Warn("alerts: evaluator lookup failed", "err", err)
		return
	}
	if !legacy {
		return
	}
	alerts, err := h.Store.ListAlerts(ctx)
	if err != nil {
		slog.Warn("alerts: list failed", "err", err)
		return
	}
	for _, a := range alerts {
		if !a.Enabled {
			continue
		}
		val, err := h.readAlertMetric(ctx, a.Metric)
		if err != nil {
			slog.Warn("alerts: metric read failed", "name", a.Name, "metric", a.Metric, "err", err)
			continue
		}
		breached := (a.Op == ">" && val > a.Threshold) || (a.Op == "<" && val < a.Threshold)
		newState := "ok"
		if breached {
			newState = "firing"
		}
		transition := newState
		if transition == a.State {
			transition = ""
		}
		updated, err := h.Store.EvaluateAlert(ctx, a, val, transition)
		if err != nil {
			slog.Warn("alerts: update state failed", "name", a.Name, "err", err)
			continue
		}
		if !updated || transition == "" {
			continue
		}
		if err := h.fireAlertWebhook(a, val, newState); err != nil {
			slog.Warn("alerts: webhook failed", "name", a.Name, "err", err)
		}
	}
}

func (h *Handler) readAlertMetric(ctx context.Context, metric string) (float64, error) {
	switch metric {
	case "ci_queue_depth":
		if h.CI == nil {
			return 0, fmt.Errorf("ci engine not initialized")
		}
		return float64(h.CI.Stats().QueueDepth), nil
	case "ci_active_jobs":
		if h.CI == nil {
			return 0, fmt.Errorf("ci engine not initialized")
		}
		return float64(h.CI.Stats().ActiveCancels), nil
	case "disk_pct":
		var st syscall.Statfs_t
		if err := syscall.Statfs(h.DataDir, &st); err != nil {
			return 0, err
		}
		total := float64(st.Blocks) * float64(st.Bsize)
		free := float64(st.Bavail) * float64(st.Bsize)
		if total == 0 {
			return 0, nil
		}
		return (1 - free/total) * 100, nil
	case "webhook_pending":
		n, _ := h.Store.WebhookPendingCount(ctx)
		return float64(n), nil
	case "failed_pushes_5m":
		n, _ := h.Store.FailedPushes(ctx, 5*time.Minute)
		return float64(n), nil
	}
	return 0, fmt.Errorf("unknown metric: %s", metric)
}

func (h *Handler) fireAlertWebhook(a store.Alert, value float64, state string) error {
	payload := map[string]any{
		"alert":     a.Name,
		"metric":    a.Metric,
		"op":        a.Op,
		"threshold": a.Threshold,
		"value":     value,
		"state":     state, // "firing" | "ok" | "test"
		"fired_at":  time.Now().UTC().Format(time.RFC3339),
	}
	var body []byte
	contentType := "application/json"
	switch a.Transformer {
	case "slack":
		emoji := ":white_check_mark:"
		verb := "recovered"
		if state == "firing" {
			emoji = ":fire:"
			verb = "FIRING"
		} else if state == "test" {
			emoji = ":test_tube:"
			verb = "TEST"
		}
		text := fmt.Sprintf("%s *%s* %s — %s %s %.2f (current: %.2f)",
			emoji, a.Name, verb, a.Metric, a.Op, a.Threshold, value)
		body, _ = json.Marshal(map[string]string{"text": text})
	default:
		body, _ = json.Marshal(payload)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, "POST", a.WebhookURL, bytes.NewReader(body))
	if err != nil {
		return err
	}
	req.Header.Set("Content-Type", contentType)
	req.Header.Set("User-Agent", "forged-alerts/1")
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	if resp.StatusCode >= 400 {
		preview, _ := io.ReadAll(io.LimitReader(resp.Body, 200))
		return fmt.Errorf("HTTP %d: %s", resp.StatusCode, strings.TrimSpace(string(preview)))
	}
	return nil
}
