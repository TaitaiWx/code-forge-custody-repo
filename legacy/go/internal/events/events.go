// Package events emits webhook deliveries for repo lifecycle events.
//
// Subscribers: any rows in the `webhooks` table for the given repo whose
// `events` field contains a matching event name (e.g. "push", "pr.opened").
//
// The dispatcher retries stored deliveries and signs requests using
// X-Forged-Signature when a webhook has a secret.
package events

import (
	"bytes"
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

type Emitter struct {
	st     *store.Store
	client *http.Client

	stop     chan struct{}
	stopOnce sync.Once
	inflight chan struct{}
	wg       sync.WaitGroup
}

const concurrentDeliveries = 32

func New(st *store.Store) *Emitter {
	return &Emitter{
		st:       st,
		client:   &http.Client{Timeout: 10 * time.Second},
		stop:     make(chan struct{}),
		inflight: make(chan struct{}, concurrentDeliveries),
	}
}

// Emit enqueues a delivery row for every matching subscriber. The dispatcher
// goroutine (StartDispatcher) handles actual HTTP POST + retry.
func (e *Emitter) Emit(ctx context.Context, repoID int64, event string, payload any) {
	if e == nil || e.st == nil {
		return
	}
	if err := Enqueue(ctx, e.st, repoID, event, payload, time.Now()); err != nil {
		slog.Warn("events: enqueue", "err", err)
	}
}

// Enqueue reports write failures so a durable event source can try again.
func Enqueue(ctx context.Context, st *store.Store, repoID int64, event string, payload any, at time.Time) error {
	hooks, err := st.ListWebhooks(ctx, repoID)
	if err != nil {
		return err
	}
	if len(hooks) == 0 {
		return nil
	}
	body := map[string]any{
		"event":     event,
		"timestamp": at.UTC().Format(time.RFC3339Nano),
		"data":      payload,
	}
	jsonBody, err := json.Marshal(body)
	if err != nil {
		return err
	}
	var failures []error
	for _, h := range hooks {
		if !h.Active {
			continue
		}
		if !subscribes(h.Events, event) {
			continue
		}
		if _, err := st.EnqueueWebhookDelivery(ctx, h.ID, repoID, event, string(jsonBody)); err != nil {
			failures = append(failures, err)
		}
	}
	return errors.Join(failures...)
}

// StartDispatcher kicks off a worker that polls webhook_deliveries and runs
// pending rows with exponential backoff (5s, 30s, 2m, 10m, 1h capped).
func (e *Emitter) StartDispatcher(ctx context.Context) {
	e.wg.Go(func() { e.dispatcherLoop(ctx) })
}

func (e *Emitter) Stop() {
	e.stopOnce.Do(func() { close(e.stop) })
	e.wg.Wait()
}

func (e *Emitter) dispatcherLoop(ctx context.Context) {
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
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
	free := cap(e.inflight) - len(e.inflight)
	if free == 0 || ctx.Err() != nil {
		return
	}
	deliveries, err := e.st.ClaimWebhookDeliveries(ctx, time.Now(), free)
	if err != nil {
		if ctx.Err() == nil {
			slog.Warn("events: claim pending deliveries", "err", err)
		}
		return
	}
	for _, d := range deliveries {
		e.inflight <- struct{}{}
		e.wg.Go(func() {
			defer func() { <-e.inflight }()
			e.runOne(ctx, d)
		})
	}
}

func (e *Emitter) runOne(ctx context.Context, d *store.WebhookDelivery) {
	requestCtx, cancelRequest := context.WithTimeout(ctx, 15*time.Second)
	defer cancelRequest()
	hook, err := e.st.LookupWebhook(requestCtx, d.WebhookID)
	if err != nil {
		if !errors.Is(err, store.ErrNotFound) && ctx.Err() == nil {
			slog.Warn("events: load claimed webhook", "delivery_id", d.ID, "err", err)
		}
		return
	}
	if !hook.Active {
		e.completeDelivery(ctx, d, 0, "webhook disabled", time.Time{})
		return
	}
	status, deliverErr := e.deliverOnce(requestCtx, hook, d)
	if deliverErr == nil && status >= 200 && status < 300 {
		e.completeDelivery(ctx, d, status, "", time.Time{})
		return
	}
	if ctx.Err() != nil {
		// A terminating process may not know whether the receiver accepted
		// the request. The next worker retries using the same delivery ID.
		return
	}
	msg := fmt.Sprintf("HTTP %d", status)
	if deliverErr != nil {
		msg = deliverErr.Error()
	}
	var retryAt time.Time
	if d.Attempts+1 < d.AttemptMax {
		idx := min(d.Attempts, len(backoffSchedule)-1)
		retryAt = time.Now().Add(backoffSchedule[idx])
	}
	e.completeDelivery(ctx, d, status, msg, retryAt)
}

func (e *Emitter) completeDelivery(ctx context.Context, d *store.WebhookDelivery, status int, message string, retryAt time.Time) {
	commitCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 3*time.Second)
	defer cancel()
	if err := e.st.CompleteWebhookDelivery(commitCtx, d, status, message, retryAt); err != nil {
		if !errors.Is(err, store.ErrNotFound) {
			slog.Warn("events: record delivery result", "delivery_id", d.ID, "err", err)
		}
		return
	}
	e.st.RecordWebhookDelivery(commitCtx, d.WebhookID, status)
}

// deliverOnce performs a single POST attempt. Returns (status, error).
// If the webhook has a transformer (slack/dingtalk/feishu), reshape the
// payload before sending. The HMAC signature is computed over the ORIGINAL
// canonical payload so receivers can still verify forged authenticity.
func (e *Emitter) deliverOnce(ctx context.Context, h *store.Webhook, d *store.WebhookDelivery) (int, error) {
	payload := []byte(d.Payload)
	body := payload
	if h.Transformer != "" && h.Transformer != "raw" {
		tr := applyTransformer(h.Transformer, d.Event, payload)
		body = tr.Body
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, h.URL, bytes.NewReader(body))
	if err != nil {
		return 0, err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("User-Agent", "forged/1.0")
	req.Header.Set("X-Forged-Event", d.Event)
	req.Header.Set("X-Forged-Delivery", strconv.FormatInt(d.ID, 10))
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
