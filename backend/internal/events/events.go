// Package events emits webhook deliveries for repo lifecycle events.
//
// Subscribers: any rows in the `webhooks` table for the given repo whose
// `events` field contains a matching event name (e.g. "push", "pr.opened").
//
// Delivery is best-effort fire-and-forget POST with HMAC-SHA256 signature
// (X-Forged-Signature: sha256=<hex>) when the webhook has a secret.
package events

import (
	"bytes"
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"log/slog"
	"net/http"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

type Emitter struct {
	st     *store.Store
	client *http.Client

	stop chan struct{}
}

func New(st *store.Store) *Emitter {
	return &Emitter{
		st:     st,
		client: &http.Client{Timeout: 10 * time.Second},
		stop:   make(chan struct{}),
	}
}

// Emit enqueues a delivery row for every matching subscriber. The dispatcher
// goroutine (StartDispatcher) handles actual HTTP POST + retry.
func (e *Emitter) Emit(ctx context.Context, repoID int64, event string, payload any) {
	if e == nil || e.st == nil {
		return
	}
	hooks, err := e.st.ListWebhooks(ctx, repoID)
	if err != nil {
		slog.Warn("events: list webhooks", "err", err)
		return
	}
	if len(hooks) == 0 {
		return
	}
	body := map[string]any{
		"event":     event,
		"timestamp": time.Now().UTC().Format(time.RFC3339Nano),
		"data":      payload,
	}
	jsonBody, err := json.Marshal(body)
	if err != nil {
		slog.Warn("events: marshal payload", "err", err)
		return
	}
	for _, h := range hooks {
		if !h.Active {
			continue
		}
		if !subscribes(h.Events, event) {
			continue
		}
		if _, err := e.st.EnqueueWebhookDelivery(ctx, h.ID, repoID, event, string(jsonBody)); err != nil {
			slog.Warn("events: enqueue", "err", err)
		}
	}
}

// StartDispatcher kicks off a worker that polls webhook_deliveries and runs
// pending rows with exponential backoff (5s, 30s, 2m, 10m, 1h capped).
func (e *Emitter) StartDispatcher(ctx context.Context) {
	go e.dispatcherLoop(ctx)
}

func (e *Emitter) Stop() {
	select {
	case <-e.stop:
	default:
		close(e.stop)
	}
}

func (e *Emitter) dispatcherLoop(ctx context.Context) {
	tick := time.NewTicker(2 * time.Second)
	defer tick.Stop()
	gcTick := time.NewTicker(1 * time.Hour)
	defer gcTick.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-e.stop:
			return
		case <-tick.C:
			e.runDue(ctx)
		case <-gcTick.C:
			// Keep webhook_deliveries from growing forever (default 30 days).
			if n, err := e.st.PruneOldDeliveries(ctx, 30*24*time.Hour); err == nil && n > 0 {
				slog.Info("webhook deliveries pruned", "removed", n)
			}
		}
	}
}

// backoffSchedule picks the next_run delay for a delivery based on current attempt count.
var backoffSchedule = []time.Duration{
	5 * time.Second, 30 * time.Second, 2 * time.Minute, 10 * time.Minute, 1 * time.Hour,
}

func (e *Emitter) runDue(ctx context.Context) {
	deliveries, err := e.st.PickPendingDeliveries(ctx, 32)
	if err != nil {
		slog.Warn("events: pick pending", "err", err)
		return
	}
	for _, d := range deliveries {
		go e.runOne(ctx, d)
	}
}

func (e *Emitter) runOne(ctx context.Context, d *store.WebhookDelivery) {
	hook, err := e.st.LookupWebhook(ctx, d.WebhookID)
	if err != nil {
		_ = e.st.MarkDeliveryRetry(ctx, d.ID, 0, "webhook missing", time.Now(), true)
		return
	}
	status, deliverErr := e.deliverOnce(hook, d.Event, []byte(d.Payload))
	e.st.RecordWebhookDelivery(ctx, hook.ID, status)
	ok := deliverErr == nil && status >= 200 && status < 300
	if ok {
		_ = e.st.MarkDeliverySuccess(ctx, d.ID, status)
		return
	}
	attempt := d.Attempts + 1
	exhausted := attempt >= d.AttemptMax
	idx := attempt - 1
	if idx >= len(backoffSchedule) {
		idx = len(backoffSchedule) - 1
	}
	next := time.Now().Add(backoffSchedule[idx])
	msg := ""
	if deliverErr != nil {
		msg = deliverErr.Error()
	} else {
		msg = fmt.Sprintf("HTTP %d", status)
	}
	_ = e.st.MarkDeliveryRetry(ctx, d.ID, status, msg, next, exhausted)
}

// deliverOnce performs a single POST attempt. Returns (status, error).
// If the webhook has a transformer (slack/dingtalk/feishu), reshape the
// payload before sending. The HMAC signature is computed over the ORIGINAL
// canonical payload so receivers can still verify forged authenticity.
func (e *Emitter) deliverOnce(h *store.Webhook, event string, payload []byte) (int, error) {
	body := payload
	if h.Transformer != "" && h.Transformer != "raw" {
		tr := applyTransformer(h.Transformer, event, payload)
		body = tr.Body
	}
	req, err := http.NewRequest("POST", h.URL, bytes.NewReader(body))
	if err != nil {
		return 0, err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("User-Agent", "forged/1.0")
	req.Header.Set("X-Forged-Event", event)
	if h.Secret != "" {
		mac := hmac.New(sha256.New, []byte(h.Secret))
		mac.Write(payload)
		req.Header.Set("X-Forged-Signature", "sha256="+hex.EncodeToString(mac.Sum(nil)))
	}
	resp, err := e.client.Do(req)
	if err != nil {
		return 0, err
	}
	defer resp.Body.Close()
	return resp.StatusCode, nil
}

// subscribes reports whether event matches the comma-separated subscription list.
// A subscription "pr" matches "pr.opened", "pr.merged", etc.
func subscribes(subs, event string) bool {
	for _, s := range strings.Split(subs, ",") {
		s = strings.TrimSpace(s)
		if s == "" {
			continue
		}
		if s == "*" {
			return true
		}
		if s == event {
			return true
		}
		if strings.HasPrefix(event, s+".") {
			return true
		}
	}
	return false
}

// SignatureValid is a helper for downstream services receiving forged webhooks.
func SignatureValid(secret, header string, body []byte) bool {
	if !strings.HasPrefix(header, "sha256=") {
		return false
	}
	mac := hmac.New(sha256.New, []byte(secret))
	mac.Write(body)
	expected := "sha256=" + hex.EncodeToString(mac.Sum(nil))
	return hmac.Equal([]byte(expected), []byte(header))
}

func (e *Emitter) String() string { return fmt.Sprintf("Emitter(%p)", e) }
