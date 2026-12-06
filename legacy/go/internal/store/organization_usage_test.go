package store

import (
	"errors"
	"testing"
	"time"
)

func TestOrganizationUsagePreservesSamplesAndSplitsAttemptsAcrossUTC(t *testing.T) {
	st := newTestStore(t)
	ctx := t.Context()
	uid, err := st.CreateUser(ctx, "usage-owner", "usage@quota.test", "forgedtest1234", false)
	if err != nil {
		t.Fatal(err)
	}
	org, err := st.CreateOrg(ctx, "usage-source", "", uid)
	if err != nil {
		t.Fatal(err)
	}
	subgroup, err := st.CreateSubgroup(ctx, org.ID, "usage-projects", "", uid)
	if err != nil {
		t.Fatal(err)
	}
	destination, err := st.CreateOrg(ctx, "usage-dest", "", uid)
	if err != nil {
		t.Fatal(err)
	}
	repo, err := st.CreateRepoInOrg(ctx, uid, subgroup.ID, "project", "", true)
	if err != nil {
		t.Fatal(err)
	}
	exec := func(query string, args ...any) {
		t.Helper()
		if _, err := st.DB().ExecContext(ctx, query, args...); err != nil {
			t.Fatal(err)
		}
	}
	day := time.Now().UTC().Truncate(orgUsageDay)
	tomorrow := day.Add(orgUsageDay)
	if _, err := st.GetOrganizationUsageHistory(ctx, subgroup.ID, day, tomorrow); !errors.Is(err, ErrNotFound) {
		t.Fatalf("subgroup report error = %v", err)
	}
	exec(`UPDATE repos SET size_bytes = 123 WHERE id = ?`, repo)
	if err := st.SetOrgStorageQuota(ctx, org.ID, 1024); err != nil {
		t.Fatal(err)
	}
	concurrent := make(chan error, 2)
	for range 2 {
		go func() { concurrent <- st.RecordOrganizationStorageSamples(ctx) }()
	}
	for range 2 {
		if err := <-concurrent; err != nil {
			t.Fatal(err)
		}
	}
	exec(`UPDATE repos SET size_bytes = 456 WHERE id = ?`, repo)
	if err := st.recordOrganizationStorageSample(ctx, org.ID, day.Add(23*time.Hour)); err != nil {
		t.Fatal(err)
	}

	pipeline, err := st.CreatePipeline(ctx, repo, "revision", "main", "test.yml", "push")
	if err != nil {
		t.Fatal(err)
	}
	job, err := st.CreateJob(ctx, pipeline.ID, "test", "alpine")
	if err != nil {
		t.Fatal(err)
	}
	exec(`UPDATE jobs SET status = 'running', started_at = ? WHERE id = ?`, fixedUTC(tomorrow.Add(-1500*time.Millisecond)), job)
	exec(`UPDATE jobs SET status = 'running' WHERE id = ?`, job)
	exec(`UPDATE jobs SET status = 'success', finished_at = ? WHERE id = ?`, fixedUTC(tomorrow.Add(2500*time.Millisecond)), job)
	exec(`UPDATE jobs SET status = 'success' WHERE id = ?`, job)
	if err := st.UpdatePipelineStatus(ctx, pipeline.ID, "success"); err != nil {
		t.Fatal(err)
	}
	if err := st.TransferRepo(ctx, repo, uid, &destination.ID); err != nil {
		t.Fatal(err)
	}
	if err := st.HardDeleteRepo(ctx, repo); err != nil {
		t.Fatal(err)
	}
	report, err := st.GetOrganizationUsageHistory(ctx, org.ID, day, tomorrow.Add(orgUsageDay))
	if err != nil || len(report.Days) != 2 {
		t.Fatalf("usage history: %+v %v", report, err)
	}
	sample := report.Days[0].Storage
	if sample == nil || sample.UsedBytes != 123 || sample.GitBytes != 123 || sample.QuotaBytes != 1024 {
		t.Fatalf("stored sample changed: %+v", sample)
	}
	if report.Days[1].Storage != nil {
		t.Errorf("missing sample was filled: %+v", report.Days[1].Storage)
	}
	checkCI := func(index int, want CIUsageTotals) {
		t.Helper()
		if got := report.Days[index].CI; got == nil || *got != want {
			t.Fatalf("day %d CI = %+v, want %+v", index, got, want)
		}
	}
	checkCI(0, CIUsageTotals{AttemptsStarted: 1, LocalRunMillis: 1500})
	checkCI(1, CIUsageTotals{AttemptsFinished: 1, LocalRunMillis: 2500})
	other, err := st.GetOrganizationUsageHistory(ctx, destination.ID, day, tomorrow)
	if err != nil || len(other.Days) != 1 || other.Days[0].CI == nil || *other.Days[0].CI != (CIUsageTotals{}) {
		t.Fatalf("usage moved to destination: %+v %v", other, err)
	}
}

func TestOrganizationUsagePrunesExpiredRecordsInBatches(t *testing.T) {
	st := newTestStore(t)
	ctx := t.Context()
	now := time.Now().UTC()
	old := now.AddDate(0, 0, -orgUsageRetentionDays-1).UnixMilli()
	_, err := st.DB().ExecContext(ctx, `WITH RECURSIVE series(i) AS (
			SELECT 1 UNION ALL SELECT i + 1 FROM series WHERE i < 1001
		)
		INSERT INTO organization_ci_attempts
			(org_id, repo_id, pipeline_id, job_id, executor, started_ms, finished_ms, outcome)
		SELECT 1, 1, 1, i, 'local', ?, ?, 'success' FROM series`, old, old)
	if err != nil {
		t.Fatal(err)
	}
	_, err = st.DB().ExecContext(ctx, `INSERT INTO organization_ci_attempts
		(org_id, repo_id, pipeline_id, job_id, executor, started_ms, finished_ms, outcome)
		VALUES (1, 1, 1, 2000, 'local', ?, NULL, ''), (1, 1, 1, 2001, 'local', ?, ?, 'success')`,
		old, now.UnixMilli(), now.UnixMilli())
	if err != nil {
		t.Fatal(err)
	}
	_, err = st.DB().ExecContext(ctx, `INSERT INTO organization_storage_samples
		(org_id, day_ms, observed_ms, quota_bytes, git_bytes, lfs_bytes, release_bytes, artifact_bytes, cache_bytes, package_bytes, reserved_bytes)
		VALUES (1, ?, ?, 0, 8, 0, 0, 0, 0, 0, 0), (1, ?, ?, 0, 16, 0, 0, 0, 0, 0, 0)`,
		old, old, now.Truncate(orgUsageDay).UnixMilli(), now.UnixMilli())
	if err != nil {
		t.Fatal(err)
	}
	if err := st.PruneOrganizationUsage(ctx, now); err != nil {
		t.Fatal(err)
	}
	var remaining, open, samples int
	if err := st.DB().QueryRowContext(ctx, `SELECT COUNT(*), COUNT(CASE WHEN finished_ms IS NULL THEN 1 END)
		FROM organization_ci_attempts`).Scan(&remaining, &open); err != nil || remaining != 2 || open != 1 {
		t.Fatalf("attempts retained = %d (%d active), %v", remaining, open, err)
	}
	if err := st.DB().QueryRowContext(ctx, `SELECT COUNT(*) FROM organization_storage_samples`).Scan(&samples); err != nil || samples != 1 {
		t.Fatalf("samples retained = %d, %v", samples, err)
	}
}

func TestOrganizationUsageClosesInterruptedAttemptsAtLeaseBoundary(t *testing.T) {
	st := newTestStore(t)
	ctx := t.Context()
	uid, err := st.CreateUser(ctx, "ci-usage-owner", "ci-usage@quota.test", "forgedtest1234", false)
	if err != nil {
		t.Fatal(err)
	}
	org, err := st.CreateOrg(ctx, "ci-usage", "", uid)
	if err != nil {
		t.Fatal(err)
	}
	repo, err := st.CreateRepoInOrg(ctx, uid, org.ID, "project", "", true)
	if err != nil {
		t.Fatal(err)
	}
	p, err := st.CreatePipeline(ctx, repo, "revision", "main", "test.yml", "push")
	if err != nil {
		t.Fatal(err)
	}
	local, err := st.CreateJob(ctx, p.ID, "local", "alpine")
	if err != nil {
		t.Fatal(err)
	}
	remote, err := st.CreateJob(ctx, p.ID, "remote", "alpine")
	if err != nil {
		t.Fatal(err)
	}
	runner, _, err := st.CreateRunner(ctx, RunnerScope{RepoID: &repo}, "usage-runner", []string{"self-hosted"})
	if err != nil {
		t.Fatal(err)
	}
	now := time.Now().UTC().Truncate(time.Millisecond)
	start, leaseEnd := now.Add(-2*time.Minute), now.Add(-time.Minute)
	exec := func(query string, args ...any) {
		t.Helper()
		if _, err := st.DB().ExecContext(ctx, query, args...); err != nil {
			t.Fatal(err)
		}
	}
	exec(`UPDATE pipelines SET dispatch_token = 'interrupted', dispatch_until = ? WHERE id = ?`, leaseEnd.UnixMilli(), p.ID)
	exec(`UPDATE jobs SET status = 'running', started_at = ? WHERE id = ?`, fixedUTC(start), local)
	exec(`UPDATE jobs SET status = 'running', started_at = ?, runner_id = ?, runner_lease_until = ? WHERE id = ?`,
		fixedUTC(start), runner.ID, leaseEnd.UnixMilli(), remote)
	id, err := st.ClaimPipelineDispatch(ctx, "replacement", now, time.Minute)
	if err != nil || id != p.ID {
		t.Fatalf("pipeline recovery claim = %d %v", id, err)
	}
	if err := st.FailInterruptedPipelineJobs(WithPipelineDispatch(ctx, "replacement"), p.ID); err != nil {
		t.Fatal(err)
	}
	if err := st.ExpireRunnerLeases(ctx, now); err != nil {
		t.Fatal(err)
	}
	for _, job := range []int64{local, remote} {
		var stopped, elapsed int64
		var reason string
		if err := st.DB().QueryRowContext(ctx, `SELECT finished_ms, finished_ms - started_ms, outcome
			FROM organization_ci_attempts WHERE org_id = ? AND job_id = ?`, org.ID, job).Scan(&stopped, &elapsed, &reason); err != nil {
			t.Fatal(err)
		}
		if stopped != leaseEnd.UnixMilli() || elapsed != time.Minute.Milliseconds() || reason != "lease_expired" {
			t.Errorf("job %d stopped at %d after %dms (%s)", job, stopped, elapsed, reason)
		}
	}
}
