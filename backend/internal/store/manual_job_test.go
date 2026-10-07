package store

import (
	"context"
	"testing"
)

func TestTriggerManualJob_HappyPath(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)

	// Seed a pipeline + a manual-gated job.
	res, _ := st.DB().ExecContext(ctx,
		`INSERT INTO pipelines (repo_id, ref, commit_sha, status, trigger, created_at)
		 VALUES (?, 'refs/heads/main', 'abc', 'awaiting_approval', 'push', ?)`,
		repoID, nowUTC())
	pid, _ := res.LastInsertId()
	jid, _ := st.CreateJobFull(ctx, pid, "deploy_prod", "alpine:3.20", "", "", "")
	_ = st.SetJobStatus(ctx, jid, "manual_pending")

	// Trigger.
	if err := st.TriggerManualJob(ctx, jid); err != nil {
		t.Fatalf("TriggerManualJob: %v", err)
	}
	job, _ := st.GetJobByID(ctx, jid)
	if job.Status != "pending" {
		t.Errorf("after trigger, status = %q, want pending", job.Status)
	}
}

func TestTriggerManualJob_RejectsNonManualPending(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	res, _ := st.DB().ExecContext(ctx,
		`INSERT INTO pipelines (repo_id, ref, commit_sha, status, trigger, created_at)
		 VALUES (?, 'refs/heads/main', 'abc', 'running', 'push', ?)`,
		repoID, nowUTC())
	pid, _ := res.LastInsertId()
	jid, _ := st.CreateJobFull(ctx, pid, "deploy", "alpine:3.20", "", "", "")

	// Job is freshly created — status = 'pending', not 'manual_pending'.
	// Triggering must refuse.
	err := st.TriggerManualJob(ctx, jid)
	if err != ErrNotFound {
		t.Errorf("expected ErrNotFound on a pending (non-manual) job, got %v", err)
	}

	// Move to running. Triggering must still refuse.
	_ = st.UpdateJobStatus(ctx, jid, "running", 0)
	err = st.TriggerManualJob(ctx, jid)
	if err != ErrNotFound {
		t.Errorf("expected ErrNotFound on running job, got %v", err)
	}
}

func TestSetJobStatus_RoundTrip(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	res, _ := st.DB().ExecContext(ctx,
		`INSERT INTO pipelines (repo_id, ref, commit_sha, status, trigger, created_at)
		 VALUES (?, 'refs/heads/main', 'abc', 'running', 'push', ?)`,
		repoID, nowUTC())
	pid, _ := res.LastInsertId()
	jid, _ := st.CreateJobFull(ctx, pid, "x", "alpine:3", "", "", "")
	if err := st.SetJobStatus(ctx, jid, "manual_pending"); err != nil {
		t.Fatalf("SetJobStatus: %v", err)
	}
	job, _ := st.GetJobByID(ctx, jid)
	if job.Status != "manual_pending" {
		t.Errorf("status = %q, want manual_pending", job.Status)
	}
}
