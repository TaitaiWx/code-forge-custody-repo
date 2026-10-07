package store

import (
	"context"
	"strings"
	"testing"
)

func TestLFSObject_PutLookupRoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)

	oid := strings.Repeat("a", 64)
	o, err := st.PutLFSObject(ctx, repoID, oid, 12345, "lfs/1/aa/"+oid)
	if err != nil {
		t.Fatalf("PutLFSObject: %v", err)
	}
	if o.Size != 12345 || o.OID != oid {
		t.Errorf("round-trip mismatch: %+v", o)
	}

	got, _ := st.LookupLFSObject(ctx, repoID, oid)
	if got == nil || got.OID != oid {
		t.Errorf("lookup failed: %+v", got)
	}
}

func TestLFSObject_RejectsInvalidOID(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	if _, err := st.PutLFSObject(ctx, repoID, "tooshort", 1, "x"); err == nil {
		t.Error("expected error for short oid")
	}
}

func TestLFSObject_LookupMissReturnsNilNil(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	got, err := st.LookupLFSObject(ctx, repoID, strings.Repeat("b", 64))
	if err != nil {
		t.Errorf("expected nil err on miss, got %v", err)
	}
	if got != nil {
		t.Errorf("expected nil object on miss, got %+v", got)
	}
}

func TestLFSObject_UpsertIsIdempotent(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	oid := strings.Repeat("c", 64)
	if _, err := st.PutLFSObject(ctx, repoID, oid, 100, "p1"); err != nil {
		t.Fatal(err)
	}
	if _, err := st.PutLFSObject(ctx, repoID, oid, 200, "p2"); err != nil {
		t.Fatal(err)
	}
	got, _ := st.LookupLFSObject(ctx, repoID, oid)
	if got.Size != 200 || got.BlobPath != "p2" {
		t.Errorf("upsert didn't update: %+v", got)
	}
	total, _ := st.SumLFSBytes(ctx, repoID)
	if total != 200 {
		t.Errorf("SumLFSBytes = %d, want 200", total)
	}
}
