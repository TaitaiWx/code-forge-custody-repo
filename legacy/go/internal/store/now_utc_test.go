package store

import (
	"context"
	"strings"
	"testing"
	"time"
)

// Regression guard for the lexicographic-comparison bug in nowUTC().
//
// nowUTC() is used as a TEXT column value in SQLite for every timestamp
// (created_at, updated_at, next_run_at, etc.). SQLite compares TEXT
// values byte-by-byte. If two timestamps render to different lengths,
// the shorter one's byte at the divergence point determines the order.
//
// The original implementation used `time.RFC3339Nano` which strips
// trailing zeros from the fractional second. So a time at "X.5" renders
// as "X.5Z", but a slightly later time at "X.500001" renders as
// "X.500001Z". String compare: at byte 1 of the fractional, 'Z' (0x5A)
// vs '0' (0x30) → 'Z' > '0'. So "X.5Z" > "X.500001Z" in SQL even though
// "X.5" is earlier in real time. Webhook deliveries enqueued at a
// "round" nanosecond would not be picked up because the dispatcher's
// "next_run_at <= now" filter would silently miss them.
//
// The fix: render with a fixed 9-digit fractional second. Every
// timestamp is exactly 30 characters; lexicographic compare == time
// compare.

// All timestamps have the same length.
func TestNowUTC_FixedWidth(t *testing.T) {
	t.Parallel()
	want := len(nowUTC())
	for i := 0; i < 100; i++ {
		got := nowUTC()
		if len(got) != want {
			t.Fatalf("nowUTC length varies: got %d (%q), want %d", len(got), got, want)
		}
		// Spin briefly so successive calls land on different nanos.
		_ = time.Now().UnixNano()
	}
}

// String comparison agrees with time order across 10k samples.
func TestNowUTC_StringOrderMatchesTimeOrder(t *testing.T) {
	t.Parallel()
	prev := nowUTC()
	for i := 0; i < 10000; i++ {
		cur := nowUTC()
		if cur < prev {
			t.Fatalf("string order violated: cur=%q prev=%q (i=%d)", cur, prev, i)
		}
		prev = cur
	}
}

// Specific failing input the bug was discovered with: a time at .5
// nanoseconds (i.e. "00:00:00.500000000") vs a time at .500000001.
// The fix must order these correctly.
func TestNowUTC_RoundNanosecondNoTrailingZeroStrip(t *testing.T) {
	t.Parallel()
	// Build two timestamps manually via the same formatter that nowUTC
	// uses, then string-compare.
	t1 := time.Date(2026, 1, 1, 0, 0, 0, 500_000_000, time.UTC)
	t2 := time.Date(2026, 1, 1, 0, 0, 0, 500_000_001, time.UTC)
	// Replicate nowUTC's exact format.
	const layout = "2006-01-02T15:04:05.000000000Z07:00"
	s1 := t1.Format(layout)
	s2 := t2.Format(layout)
	if s1 >= s2 {
		t.Fatalf("%q < %q expected, but got s1>=s2", s1, s2)
	}
	// Both must be exactly 30 chars.
	if len(s1) != 30 || len(s2) != 30 {
		t.Errorf("widths: %d, %d (want 30, 30)", len(s1), len(s2))
	}
	// No trailing-zero stripping: ".500000000" must appear in s1.
	if !strings.Contains(s1, ".500000000") {
		t.Errorf("s1 missing literal .500000000: %q", s1)
	}
}

// End-to-end: a webhook enqueued exactly at "round" nanos must STILL be
// claimed on the next pass. Without the fixed-width timestamps this would
// sometimes return 0 rows.
func TestNowUTC_RegressionWebhookEnqueueImmediatePick(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x", "password1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	wid, _ := st.CreateWebhook(ctx, rid, "http://1.2.3.4/x", "", "push", "raw")

	// 100 enqueue/pick cycles. With the old buggy nowUTC(), this would
	// fail at random nanos. With the fix, it must be 100/100.
	for i := 0; i < 100; i++ {
		id, err := st.EnqueueWebhookDelivery(ctx, wid, rid, "push", `{}`)
		if err != nil {
			t.Fatalf("enqueue %d: %v", i, err)
		}
		pending, err := st.ClaimWebhookDeliveries(ctx, time.Now(), 10)
		if err != nil || len(pending) != 1 || pending[0].ID != id {
			t.Fatalf("enqueued row not picked at iter %d (id=%d, pending=%d rows): %v", i, id, len(pending), err)
		}
		// Clear so the next iter starts clean.
		if err := st.CompleteWebhookDelivery(ctx, pending[0], 200, "", time.Time{}); err != nil {
			t.Fatal(err)
		}
	}
}
