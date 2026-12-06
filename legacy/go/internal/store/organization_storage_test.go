package store

import (
	"context"
	"errors"
	"fmt"
	"testing"
)

func TestOrganizationStorageReservationsFenceConcurrentUploads(t *testing.T) {
	st := newTestStore(t)
	ctx := t.Context()
	uid, err := st.CreateUser(ctx, "storage-owner", "owner@quota.test", "forgedtest1234", false)
	if err != nil {
		t.Fatal(err)
	}
	org, err := st.CreateOrg(ctx, "storage-workspace", "", uid)
	if err != nil {
		t.Fatal(err)
	}
	destination, err := st.CreateOrg(ctx, "storage-destination", "", uid)
	if err != nil {
		t.Fatal(err)
	}
	if err := st.SetOrgStorageQuota(ctx, org.ID, 10); err != nil {
		t.Fatal(err)
	}
	const workers = 6
	type upload struct {
		repoID, releaseID int64
	}
	type result struct {
		upload
		context context.Context
		finish  func()
		err     error
	}
	uploads := make([]upload, 0, workers)
	for i := range workers {
		child, err := st.CreateSubgroup(ctx, org.ID, fmt.Sprintf("team-%d", i), "", uid)
		if err != nil {
			t.Fatal(err)
		}
		repo, err := st.CreateRepoInOrg(ctx, uid, child.ID, "repo", "", true)
		if err != nil {
			t.Fatal(err)
		}
		release, err := st.CreateRelease(ctx, repo, uid, "v1", "v1", "", false, false)
		if err != nil {
			t.Fatal(err)
		}
		uploads = append(uploads, upload{repo, release.ID})
	}
	start := make(chan struct{})
	finished := make(chan result, workers)
	for _, u := range uploads {
		go func() {
			<-start
			lease, done, err := st.ReserveStorage(ctx, u.repoID, 6, "")
			finished <- result{u, lease, done, err}
		}()
	}
	close(start)
	var admitted []result
	for range workers {
		r := <-finished
		if r.err == nil {
			t.Cleanup(r.finish)
			admitted = append(admitted, r)
		} else if !errors.Is(r.err, ErrStorageQuotaExceeded) {
			t.Errorf("reserve = %v", r.err)
		}
	}
	if len(admitted) != 1 {
		t.Fatalf("%d uploads were admitted to a 10-byte budget with 6-byte requests", len(admitted))
	}
	first := admitted[0]
	if err := st.TransferRepo(ctx, first.repoID, uid, &destination.ID); !errors.Is(err, ErrStorageTransferBusy) {
		t.Fatalf("transfer with live upload reservation = %v", err)
	}
	if _, err := st.AddReleaseAsset(first.context, first.releaseID, "asset", "text/plain", "asset", 6); err != nil {
		t.Fatal(err)
	}
	usage, err := st.GetOrgStorageUsage(ctx, org.ID)
	if err != nil || usage.UsedBytes != 6 || usage.ReservedBytes != 0 {
		t.Fatalf("usage after consuming the reservation = %+v %v", usage, err)
	}
	if err := st.SetOrgStorageQuota(ctx, destination.ID, 5); err != nil {
		t.Fatal(err)
	}
	if err := st.TransferRepo(ctx, first.repoID, uid, &destination.ID); !errors.Is(err, ErrStorageQuotaExceeded) {
		t.Fatalf("transfer to a workspace without enough capacity = %v", err)
	}
	lease, done, err := st.ReserveStorage(ctx, first.repoID, 4, "")
	if err != nil {
		t.Fatal(err)
	}
	defer done()
	id := lease.Value(storageReservationContextKey{}).(string)
	if _, err := st.DB().ExecContext(ctx, `UPDATE storage_upload_reservations SET expires_at = 0 WHERE id = ?`, id); err != nil {
		t.Fatal(err)
	}
	if _, err := st.AddReleaseAsset(lease, first.releaseID, "expired", "text/plain", "expired", 4); !errors.Is(err, ErrStorageReservationExpired) {
		t.Fatalf("expired reservation committed metadata: %v", err)
	}
	if err := st.ExpireStorageReservations(ctx); err != nil {
		t.Fatal(err)
	}
	if _, finish, err := st.ReserveStorage(ctx, first.repoID, 4, ""); err != nil {
		t.Fatalf("expired reservation still occupied capacity: %v", err)
	} else {
		finish()
	}
}
