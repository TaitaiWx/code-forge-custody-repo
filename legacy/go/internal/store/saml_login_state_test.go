package store

import (
	"context"
	"errors"
	"sync"
	"testing"
	"time"
)

func TestSAMLAssertionClaimIsSharedAndAtomic(t *testing.T) {
	t.Parallel()
	ctx := context.Background()
	dsn := testDSN(t)
	first, err := Open(dsn)
	if err != nil {
		t.Fatal(err)
	}
	defer first.Close()
	if err := first.Migrate(ctx); err != nil {
		t.Fatal(err)
	}
	second, err := Open(dsn)
	if err != nil {
		t.Fatal(err)
	}
	defer second.Close()
	now := time.Now()
	expires := now.Add(time.Minute)
	if err := first.SaveSAMLRequest(ctx, "corp", "request-a", SAMLRequestState{ReturnTo: "/repos"}, expires); err != nil {
		t.Fatal(err)
	}
	if err := second.SaveSAMLRequest(ctx, "corp", "request-b", SAMLRequestState{ReturnTo: "/repos"}, expires); err != nil {
		t.Fatal(err)
	}
	start := make(chan struct{})
	results := make(chan error, 2)
	var workers sync.WaitGroup
	for _, replica := range []struct {
		db      *Store
		request string
	}{{first, "request-a"}, {second, "request-b"}} {
		workers.Go(func() {
			<-start
			_, err := replica.db.ConsumeSAMLAssertion(ctx, "corp", "shared-assertion", replica.request, now, expires)
			results <- err
		})
	}
	close(start)
	workers.Wait()
	close(results)
	var accepted int
	for err := range results {
		if err == nil {
			accepted++
		} else if !errors.Is(err, ErrSAMLAssertionUsed) {
			t.Fatalf("concurrent claim: %v", err)
		}
	}
	if accepted != 1 {
		t.Fatalf("accepted the same assertion %d times", accepted)
	}
	var remaining int
	if err := first.DB().QueryRow(`SELECT COUNT(*) FROM saml_login_state WHERE kind = 'request'`).Scan(&remaining); err != nil || remaining != 1 {
		t.Fatalf("rejected claim should preserve its pending request: remaining=%d err=%v", remaining, err)
	}
	if err := first.SaveSAMLRequest(ctx, "corp", "scoped-request", SAMLRequestState{ReturnTo: "/repos"}, expires); err != nil {
		t.Fatal(err)
	}
	if _, err := second.ConsumeSAMLAssertion(ctx, "other", "other-assertion", "scoped-request", now, expires); !errors.Is(err, ErrSAMLRequestNotPending) {
		t.Fatalf("another provider matched a request: %v", err)
	}
	if _, err := second.ConsumeSAMLAssertion(ctx, "corp", "late-assertion", "scoped-request", expires, expires.Add(time.Minute)); !errors.Is(err, ErrSAMLRequestNotPending) {
		t.Fatalf("expired request matched an assertion: %v", err)
	}
	if err := second.PruneExpiredSAMLState(ctx, expires); err != nil {
		t.Fatal(err)
	}
	if err := first.DB().QueryRow(`SELECT COUNT(*) FROM saml_login_state`).Scan(&remaining); err != nil || remaining != 0 {
		t.Fatalf("expired state retained: remaining=%d err=%v", remaining, err)
	}
}
