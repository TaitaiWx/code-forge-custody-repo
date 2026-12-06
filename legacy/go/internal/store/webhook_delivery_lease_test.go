package store

import (
	"errors"
	"testing"
	"time"
)

func TestWebhookDeliveryLeaseRecoversAcrossConnections(t *testing.T) {
	t.Parallel()
	ctx := t.Context()
	dsn := testDSN(t)
	first, err := Open(dsn)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = first.Close() })
	if err := first.Migrate(ctx); err != nil {
		t.Fatal(err)
	}
	second, err := Open(dsn)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = second.Close() })
	uid, err := first.CreateUser(ctx, "alice", "alice@example.test", "alicepass1234", false)
	if err != nil {
		t.Fatal(err)
	}
	repo, err := first.CreateRepo(ctx, uid, "repo", "", false)
	if err != nil {
		t.Fatal(err)
	}
	hook, err := first.CreateWebhook(ctx, repo, "http://127.0.0.1/fixture", "", "push", "raw")
	if err != nil {
		t.Fatal(err)
	}
	id, err := first.EnqueueWebhookDelivery(ctx, hook, repo, "push", `{}`)
	if err != nil {
		t.Fatal(err)
	}
	now := time.Now()
	type claimResult struct {
		rows []*WebhookDelivery
		err  error
	}
	start := make(chan struct{})
	results := make(chan claimResult, 2)
	for _, s := range []*Store{first, second} {
		go func() {
			<-start
			rows, err := s.ClaimWebhookDeliveries(ctx, now, 5)
			results <- claimResult{rows, err}
		}()
	}
	close(start)
	var claims []*WebhookDelivery
	for range 2 {
		result := <-results
		if result.err != nil {
			t.Fatal(result.err)
		}
		claims = append(claims, result.rows...)
	}
	if len(claims) != 1 || claims[0].ID != id || claims[0].LeaseToken == "" {
		t.Fatalf("expected one claim for delivery %d, got %+v", id, claims)
	}
	if rows, err := second.ClaimWebhookDeliveries(ctx, now.Add(WebhookDeliveryLease-time.Second), 5); err != nil || len(rows) != 0 {
		t.Fatalf("live lease was reclaimable: %v %v", rows, err)
	}
	takeover, err := second.ClaimWebhookDeliveries(ctx, now.Add(WebhookDeliveryLease), 5)
	if err != nil || len(takeover) != 1 || takeover[0].ID != id || takeover[0].LeaseToken == claims[0].LeaseToken {
		t.Fatalf("expired lease did not transfer: %v %v", takeover, err)
	}
	if err := first.CompleteWebhookDelivery(ctx, claims[0], 500, "late failure", time.Time{}); !errors.Is(err, ErrNotFound) {
		t.Fatalf("obsolete claim changed delivery: %v", err)
	}
	if err := second.CompleteWebhookDelivery(ctx, takeover[0], 204, "", time.Time{}); err != nil {
		t.Fatal(err)
	}
	rows, err := first.ListDeliveriesForWebhook(ctx, repo, hook, 5)
	if err != nil || len(rows) != 1 || rows[0].Status != "success" || rows[0].Attempts != 1 || rows[0].LeaseToken != "" {
		t.Fatalf("final delivery state: %v %v", rows, err)
	}
	otherRepo, err := first.CreateRepo(ctx, uid, "other", "", true)
	if err != nil {
		t.Fatal(err)
	}
	if rows, err := first.ListDeliveriesForWebhook(ctx, otherRepo, hook, 5); err != nil || len(rows) != 0 {
		t.Fatalf("delivery history was not scoped to its repository: %v %v", rows, err)
	}
}
