package events

import (
	"context"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"sync"
	"testing"

	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/store/storetest"
)

// Dispatcher / deliverOnce integration tests. The webhook delivery
// path actually sends real HTTP — we use httptest.Server as the target
// so the behavior under success / 4xx / 5xx / signature can be asserted
// without a real external service.

func newStore(t *testing.T) *store.Store {
	t.Helper()
	dbPath := filepath.Join(t.TempDir(), "events_test.db")
	storetest.WriteMigrated(t, dbPath)
	st, err := store.Open(dbPath)
	if err != nil {
		t.Fatalf("open: %v", err)
	}
	if err := st.Migrate(context.Background()); err != nil {
		t.Fatalf("migrate: %v", err)
	}
	t.Cleanup(func() { st.Close() })
	return st
}

// seedRepoAndHook is a setup helper: creates a user, a repo, and a
// webhook pointing at the given URL with the given subscription string.
func seedRepoAndHook(t *testing.T, st *store.Store, hookURL, secret, events string) int64 {
	t.Helper()
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, err := st.CreateRepo(ctx, uid, "r", "", false)
	if err != nil {
		t.Fatalf("repo: %v", err)
	}
	hid, err := st.CreateWebhook(ctx, rid, hookURL, secret, events, "")
	if err != nil {
		t.Fatalf("hook: %v", err)
	}
	_ = hid
	return rid
}

// ---------------- Emit path ----------------

// Emit fans out to a webhook that subscribes. The delivery is queued
// in the store (we don't run the dispatcher); we observe via
// WebhookPendingCount.
func TestEmit_QueuesDeliveryForSubscribingWebhook(t *testing.T) {
	st := newStore(t)
	rid := seedRepoAndHook(t, st, "http://example.com/hook", "sekret", "push")
	em := New(st)
	ctx := context.Background()

	em.Emit(ctx, rid, "push", map[string]any{"sha": "abc"})

	pending, err := st.WebhookPendingCount(ctx)
	if err != nil {
		t.Fatalf("pending: %v", err)
	}
	if pending != 1 {
		t.Errorf("after Emit('push'): pending=%d, want 1", pending)
	}
}

// Emit with no subscribing hook: pending stays at 0.
func TestEmit_NoSubscribersNoQueuing(t *testing.T) {
	st := newStore(t)
	rid := seedRepoAndHook(t, st, "http://example.com/hook", "", "push") // only subscribes to push
	em := New(st)
	em.Emit(context.Background(), rid, "issue.opened", nil)
	pending, _ := st.WebhookPendingCount(context.Background())
	if pending != 0 {
		t.Errorf("unmatched event queued anyway: pending=%d", pending)
	}
}

// Emit with empty hook list: no panic, no queue.
func TestEmit_EmptyHooksList_NoOp(t *testing.T) {
	st := newStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	em := New(st)
	em.Emit(ctx, rid, "push", nil)
	pending, _ := st.WebhookPendingCount(ctx)
	if pending != 0 {
		t.Errorf("no hooks but pending=%d", pending)
	}
}

// Hierarchical subscription: "pr" should fire for "pr.opened".
func TestEmit_HierarchicalEventNameMatches(t *testing.T) {
	st := newStore(t)
	rid := seedRepoAndHook(t, st, "http://example.com/hook", "", "pr") // subscribes to "pr.*"
	em := New(st)
	em.Emit(context.Background(), rid, "pr.opened", nil)
	pending, _ := st.WebhookPendingCount(context.Background())
	if pending != 1 {
		t.Errorf("'pr' should match 'pr.opened': pending=%d", pending)
	}
}

// Nil emitter: Emit must short-circuit safely.
func TestEmit_NilEmitterIsSafe(t *testing.T) {
	var em *Emitter
	em.Emit(context.Background(), 1, "push", nil) // must not panic
}

// ---------------- deliverOnce path (real HTTP via httptest) ----------------

// captureServer is a httptest.Server that records every POST it receives.
type captureServer struct {
	mu       sync.Mutex
	requests []capturedRequest
	respond  func(w http.ResponseWriter, r *http.Request)
}

type capturedRequest struct {
	headers http.Header
	body    []byte
}

func newCaptureServer(respond func(w http.ResponseWriter, r *http.Request)) *captureServer {
	return &captureServer{respond: respond}
}

func (c *captureServer) Server() *httptest.Server {
	return httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		c.mu.Lock()
		c.requests = append(c.requests, capturedRequest{
			headers: r.Header.Clone(),
			body:    body,
		})
		c.mu.Unlock()
		c.respond(w, r)
	}))
}

func (c *captureServer) Got() []capturedRequest {
	c.mu.Lock()
	defer c.mu.Unlock()
	out := make([]capturedRequest, len(c.requests))
	copy(out, c.requests)
	return out
}

// deliverOnce: successful 200 response from target.
func TestDeliverOnce_Success(t *testing.T) {
	cap := newCaptureServer(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusOK)
	})
	srv := cap.Server()
	defer srv.Close()

	em := New(nil) // store not needed for deliverOnce
	hook := &store.Webhook{
		ID: 1, URL: srv.URL, Secret: "shared-secret",
		Events: "push", Active: true,
	}
	status, err := em.deliverOnce(t.Context(), hook, &store.WebhookDelivery{ID: 42, Event: "push", Payload: `{"a":1}`})
	if err != nil {
		t.Fatalf("deliverOnce: %v", err)
	}
	if status != 200 {
		t.Errorf("status: want 200, got %d", status)
	}

	// Verify the request carried the expected headers + signature.
	got := cap.Got()
	if len(got) != 1 {
		t.Fatalf("want 1 request, got %d", len(got))
	}
	if got[0].headers.Get("X-Forged-Event") != "push" {
		t.Errorf("X-Forged-Event: %q", got[0].headers.Get("X-Forged-Event"))
	}
	if got[0].headers.Get("Content-Type") != "application/json" {
		t.Errorf("Content-Type: %q", got[0].headers.Get("Content-Type"))
	}
	// Signature must match HMAC-SHA256 of body with secret.
	want := mkSig("shared-secret", []byte(`{"a":1}`))
	if got[0].headers.Get("X-Forged-Signature") != want {
		t.Errorf("signature mismatch:\n got %q\n want %q",
			got[0].headers.Get("X-Forged-Signature"), want)
	}
}

// deliverOnce: target returns 4xx — status code is surfaced.
func TestDeliverOnce_TargetReturns4xx(t *testing.T) {
	cap := newCaptureServer(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusBadRequest)
	})
	srv := cap.Server()
	defer srv.Close()

	em := New(nil)
	hook := &store.Webhook{ID: 1, URL: srv.URL, Events: "push", Active: true}
	status, err := em.deliverOnce(t.Context(), hook, &store.WebhookDelivery{ID: 42, Event: "push", Payload: `{}`})
	if err != nil {
		t.Fatalf("deliverOnce: %v", err)
	}
	if status != 400 {
		t.Errorf("status: want 400, got %d", status)
	}
}

// deliverOnce: target unreachable — returns error.
func TestDeliverOnce_UnreachableTargetErrors(t *testing.T) {
	em := New(nil)
	hook := &store.Webhook{ID: 1, URL: "http://127.0.0.1:1", Events: "push", Active: true}
	_, err := em.deliverOnce(t.Context(), hook, &store.WebhookDelivery{ID: 42, Event: "push", Payload: `{}`})
	if err == nil {
		t.Error("unreachable target: expected error")
	}
}

// deliverOnce: no secret → no X-Forged-Signature header.
func TestDeliverOnce_NoSecretOmitsSignature(t *testing.T) {
	cap := newCaptureServer(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusOK)
	})
	srv := cap.Server()
	defer srv.Close()

	em := New(nil)
	hook := &store.Webhook{ID: 1, URL: srv.URL, Secret: "", Events: "push", Active: true}
	em.deliverOnce(t.Context(), hook, &store.WebhookDelivery{ID: 42, Event: "push", Payload: `{}`})

	got := cap.Got()
	if len(got) == 0 {
		t.Fatal("no request received")
	}
	if got[0].headers.Get("X-Forged-Signature") != "" {
		t.Errorf("signature header set when no secret: %q",
			got[0].headers.Get("X-Forged-Signature"))
	}
}

// deliverOnce: User-Agent is set to "forged/1.0".
func TestDeliverOnce_UserAgentForgedSlash1(t *testing.T) {
	cap := newCaptureServer(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusOK)
	})
	srv := cap.Server()
	defer srv.Close()

	em := New(nil)
	hook := &store.Webhook{ID: 1, URL: srv.URL, Events: "push", Active: true}
	em.deliverOnce(t.Context(), hook, &store.WebhookDelivery{ID: 42, Event: "push", Payload: `{}`})

	got := cap.Got()
	if got[0].headers.Get("User-Agent") != "forged/1.0" {
		t.Errorf("User-Agent: %q", got[0].headers.Get("User-Agent"))
	}
}

// ---------------- Stop ----------------

func TestStop_IsIdempotent(t *testing.T) {
	em := New(newStore(t))
	em.Stop()
	em.Stop() // second close on the stop channel must not panic
}

// ---------------- Hook with malformed URL handled gracefully ----------------

func TestDeliverOnce_MalformedURLErrors(t *testing.T) {
	em := New(nil)
	hook := &store.Webhook{ID: 1, URL: "not://valid::", Events: "push", Active: true}
	_, err := em.deliverOnce(t.Context(), hook, &store.WebhookDelivery{ID: 42, Event: "push", Payload: `{}`})
	if err == nil {
		t.Error("malformed URL: expected error")
	}
}

// ---------------- subscribes (covered in events_test.go but check
//     hierarchical with a deeper subscription) ----------------

func TestSubscribes_DeepHierarchy(t *testing.T) {
	// "pr.review" should match "pr.review.submitted" and "pr.review.dismissed".
	cases := []struct {
		sub  string
		evt  string
		want bool
	}{
		{"pr.review", "pr.review.submitted", true},
		{"pr.review", "pr.review.dismissed", true},
		{"pr.review", "pr.merged", false},
		{"pr.review", "pr.review", true},
	}
	for _, c := range cases {
		if got := subscribes(c.sub, c.evt); got != c.want {
			t.Errorf("subscribes(%q, %q) = %v, want %v", c.sub, c.evt, got, c.want)
		}
	}
}
