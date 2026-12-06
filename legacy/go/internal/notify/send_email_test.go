package notify

import (
	"context"
	"sync"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/email"
	"github.com/fengwenxuan/forged/internal/store"
)

// Round 28 batch 3: cover the previously-untested sendEmail goroutine.
// Notify() launches sendEmail in a goroutine when a mailer is wired —
// we drive it via an enabled mailer pointed at an unreachable host
// (Send errors, but it shouldn't panic the goroutine).

// Notify with a configured mailer + valid user (with email): the
// goroutine runs sendEmail, which calls mailer.Send. The mailer
// itself is configured for an unreachable host so the send fails, but
// the goroutine must NOT panic.
func TestNotify_WithMailerEnabled_SendEmailGoroutineDoesNotPanic(t *testing.T) {
	st := realStore(t)
	ctx := context.Background()
	uid, err := st.CreateUser(ctx, "alice", "alice@x.com", "alicepass1234", false)
	if err != nil {
		t.Fatal(err)
	}

	// Real Sender, configured but pointing at an unreachable port.
	// mailer.Enabled() returns true (Host + From set), Send will error.
	mailer := email.New(email.Config{
		Host: "127.0.0.1", Port: 1, From: "noreply@x.com",
	})
	if !mailer.Enabled() {
		t.Fatal("mailer should be enabled")
	}
	svc := New(st, mailer, "https://forge.example.com")

	svc.Notify(ctx, uid, nil, "issue.opened", "test summary", "/x/y/issues/1")
	// Give the goroutine time to actually attempt the send and fail.
	// 200ms is way more than 100ms net.DialTimeout is going to take
	// on a loopback unreachable port.
	time.Sleep(300 * time.Millisecond)

	// Crucial: the in-app notification was still created (sync path).
	count := st.UnreadNotificationCount(ctx, uid)
	if count < 1 {
		t.Errorf("in-app notification missing: count=%d", count)
	}
}

// User has no email → sendEmail bails before calling Send.
func TestNotify_WithMailer_EmptyEmailBails(t *testing.T) {
	st := realStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "", "alicepass1234", false)

	mailer := email.New(email.Config{
		Host: "127.0.0.1", Port: 1, From: "noreply@x.com",
	})
	svc := New(st, mailer, "https://forge.example.com")
	svc.Notify(ctx, uid, nil, "issue.opened", "summary", "/path")
	time.Sleep(50 * time.Millisecond)
	// No assertion — if it panicked, the test would have caught it.
}

// User ID doesn't exist → GetUserByID errors → sendEmail bails.
func TestNotify_WithMailer_UnknownUserBails(t *testing.T) {
	st := realStore(t)
	mailer := email.New(email.Config{
		Host: "127.0.0.1", Port: 1, From: "noreply@x.com",
	})
	svc := New(st, mailer, "https://forge.example.com")
	svc.Notify(context.Background(), 999999, nil, "kind", "summary", "/path")
	time.Sleep(50 * time.Millisecond)
}

// Concurrent Notify calls don't race.
func TestNotify_ConcurrentCallsDoNotRace(t *testing.T) {
	st := realStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "alice@x.com", "alicepass1234", false)

	mailer := email.New(email.Config{
		Host: "127.0.0.1", Port: 1, From: "noreply@x.com",
	})
	svc := New(st, mailer, "https://forge.example.com")

	var wg sync.WaitGroup
	for i := 0; i < 10; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			svc.Notify(ctx, uid, nil, "issue.opened", "summary", "/path")
		}(i)
	}
	wg.Wait()
	// Goroutines for sendEmail are still in flight; give them a moment.
	time.Sleep(300 * time.Millisecond)
	count := st.UnreadNotificationCount(ctx, uid)
	if count != 10 {
		t.Errorf("expected 10 in-app notifications, got %d", count)
	}
}

// SendTestEmail with an enabled mailer + working server (just hits the
// Send path — the unreachable port still causes an error, so Send
// itself returns it).
func TestSendTestEmail_WithUnreachableMailerSurfacesError(t *testing.T) {
	mailer := email.New(email.Config{
		Host: "127.0.0.1", Port: 1, From: "noreply@x.com",
	})
	svc := New(realStore(t), mailer, "")
	err := svc.SendTestEmail("u@x.com", "subj", "body")
	if err == nil {
		t.Error("Send to unreachable should error")
	}
}

// SendPasswordReset with an enabled mailer (unreachable) returns the
// Send error. The non-enabled path was already covered.
func TestSendPasswordReset_WithUnreachableMailer(t *testing.T) {
	mailer := email.New(email.Config{
		Host: "127.0.0.1", Port: 1, From: "noreply@x.com",
	})
	svc := New(realStore(t), mailer, "")
	u := &store.User{ID: 1, Username: "alice", Email: "alice@x.com"}
	err := svc.SendPasswordReset(context.Background(), u, "https://x/reset")
	if err == nil {
		t.Error("unreachable mailer: SendPasswordReset should error")
	}
}

// SendEmailVerification: same shape.
func TestSendEmailVerification_WithUnreachableMailer(t *testing.T) {
	mailer := email.New(email.Config{
		Host: "127.0.0.1", Port: 1, From: "noreply@x.com",
	})
	svc := New(realStore(t), mailer, "")
	u := &store.User{ID: 1, Username: "alice", Email: "alice@x.com"}
	err := svc.SendEmailVerification(context.Background(), u, "https://x/verify")
	if err == nil {
		t.Error("unreachable mailer: SendEmailVerification should error")
	}
}
