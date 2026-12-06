package store

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/depreport"
)

var ErrDependencyReportExists = errors.New("a different dependency report has already been accepted for this job")

type DependencyReportSummary struct {
	JobID        int64                    `json:"job_id"`
	JobName      string                   `json:"job_name"`
	JobStatus    string                   `json:"job_status"`
	PackageCount int                      `json:"package_count"`
	FindingCount int                      `json:"finding_count"`
	CreatedAt    string                   `json:"created_at"`
	Rescan       *DependencyRescanSummary `json:"rescan,omitempty"`
}

type DependencyReport struct {
	DependencyReportSummary
	Findings       []depreport.Finding `json:"findings"`
	RescanFindings []depreport.Finding `json:"rescan_findings,omitempty"`
}

// AddDependencyReport seals the initial upload while the authenticated job is
// still running. Retrying the same request is idempotent.
func (s *Store) AddDependencyReport(ctx context.Context, jobID int64, runnerToken string, digest [sha256.Size]byte, report depreport.Report) (bool, error) {
	findings, err := json.Marshal(report.Findings)
	if err != nil {
		return false, err
	}
	inventory, err := json.Marshal(report.Inventory)
	if err != nil {
		return false, err
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return false, err
	}
	defer tx.Rollback()
	if err := lockReportJob(ctx, tx, jobID, runnerToken); err != nil {
		return false, err
	}
	attempt := ""
	if runnerToken != "" {
		attempt = runnerJobTokenHash(runnerToken)
	}
	hash := hex.EncodeToString(digest[:])
	result, err := tx.ExecContext(ctx, `INSERT INTO dependency_reports
		(job_id, content_digest, package_count, finding_count, findings, created_at, attempt_token_hash)
		VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(job_id) DO UPDATE SET content_digest = excluded.content_digest,
			package_count = excluded.package_count, finding_count = excluded.finding_count, findings = excluded.findings,
			created_at = excluded.created_at, attempt_token_hash = excluded.attempt_token_hash
		WHERE dependency_reports.attempt_token_hash <> excluded.attempt_token_hash`,
		jobID, hash, report.PackageCount, report.FindingCount, string(findings), nowUTC(), attempt)
	if err != nil {
		return false, err
	}
	n, err := result.RowsAffected()
	if err != nil {
		return false, err
	}
	if n == 0 {
		var stored string
		if err := tx.QueryRowContext(ctx, "SELECT content_digest FROM dependency_reports WHERE job_id = ?", jobID).Scan(&stored); err != nil {
			return false, err
		}
		if stored != hash {
			return false, ErrDependencyReportExists
		}
	} else {
		if _, err := tx.ExecContext(ctx, "DELETE FROM dependency_rescans WHERE job_id = ?", jobID); err != nil {
			return false, err
		}
	}
	// A job accepted before the upgrade can supply its original inventory on
	// retry. A retry of an already tracked report keeps its current rescan.
	if _, err := tx.ExecContext(ctx, `INSERT INTO dependency_rescans (job_id, inventory, due_at)
		VALUES (?, ?, ?) ON CONFLICT(job_id) DO NOTHING`, jobID, string(inventory), time.Now().UnixMilli()); err != nil {
		return false, err
	}
	return n == 1, tx.Commit()
}

func lockReportJob(ctx context.Context, tx *sql.Tx, jobID int64, runnerToken string) error {
	query := `UPDATE jobs SET status = status WHERE id = ? AND status = 'running'
		AND EXISTS (SELECT 1 FROM pipelines p JOIN repos r ON r.id = p.repo_id
			WHERE p.id = jobs.pipeline_id AND p.` + dispatchablePipeline + ` AND r.deleted_at = '')`
	args := []any{jobID}
	if runnerToken == "" {
		query += " AND runner_id IS NULL AND runner_token_hash = ''"
	} else {
		query += ` AND runner_token_hash = ? AND runner_lease_until > ?
			AND EXISTS (SELECT 1 FROM pipelines p JOIN repos r ON r.id = p.repo_id
				JOIN runners rr ON rr.id = jobs.runner_id AND ` + runnerJobScope + `
				WHERE p.id = jobs.pipeline_id)`
		args = append(args, runnerJobTokenHash(runnerToken), time.Now().UnixMilli())
	}
	result, err := tx.ExecContext(ctx, query, args...)
	if err != nil {
		return err
	}
	n, err := result.RowsAffected()
	if err == nil && n == 0 {
		return ErrNotFound
	}
	return err
}

const dependencyReportAttempt = "d.job_id = j.id AND d.attempt_token_hash = j.runner_token_hash"
const dependencyReportColumns = `j.id, j.name, j.status, d.package_count, d.finding_count, d.created_at,
	COALESCE(r.job_id, 0), COALESCE(r.source, ''), COALESCE(r.status, ''), COALESCE(r.checked_at, ''), COALESCE(r.finding_count, 0)`
const dependencyReportFrom = " FROM dependency_reports d JOIN jobs j ON " + dependencyReportAttempt +
	" LEFT JOIN dependency_rescans r ON r.job_id = d.job_id"

type dependencyRescanFields struct {
	DependencyRescanSummary
	jobID  int64
	source string
}

func (d *DependencyReportSummary) scanFields(rescan *dependencyRescanFields) []any {
	return []any{&d.JobID, &d.JobName, &d.JobStatus, &d.PackageCount, &d.FindingCount, &d.CreatedAt,
		&rescan.jobID, &rescan.source, &rescan.Status, &rescan.CheckedAt, &rescan.FindingCount}
}

func (r *dependencyRescanFields) summary(source string) *DependencyRescanSummary {
	if r.jobID == 0 || (source == "" && r.source == "") {
		return nil
	}
	if source != "" && r.source != source {
		return &DependencyRescanSummary{Status: "pending"}
	}
	return &r.DependencyRescanSummary
}

func (s *Store) ListDependencyReports(ctx context.Context, pipelineID int64, source string) ([]DependencyReportSummary, error) {
	rows, err := s.readDB().QueryContext(ctx, `SELECT `+dependencyReportColumns+dependencyReportFrom+
		" WHERE j.pipeline_id = ? ORDER BY j.id", pipelineID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []DependencyReportSummary{}
	for rows.Next() {
		var report DependencyReportSummary
		var rescan dependencyRescanFields
		if err := rows.Scan(report.scanFields(&rescan)...); err != nil {
			return nil, err
		}
		report.Rescan = rescan.summary(source)
		out = append(out, report)
	}
	return out, rows.Err()
}

func (s *Store) GetDependencyReport(ctx context.Context, pipelineID, jobID int64, source string) (DependencyReport, error) {
	var report DependencyReport
	var rescan dependencyRescanFields
	var findings, rescanFindings string
	err := s.readDB().QueryRowContext(ctx, `SELECT `+dependencyReportColumns+", d.findings, COALESCE(r.findings, '[]')"+dependencyReportFrom+
		" WHERE j.pipeline_id = ? AND j.id = ?", pipelineID, jobID).Scan(append(report.scanFields(&rescan), &findings, &rescanFindings)...)
	if errors.Is(err, sql.ErrNoRows) {
		return report, ErrNotFound
	}
	if err != nil {
		return report, err
	}
	if err := json.Unmarshal([]byte(findings), &report.Findings); err != nil {
		return report, err
	}
	report.Rescan = rescan.summary(source)
	if report.Rescan != nil && report.Rescan.CheckedAt != "" {
		if err := json.Unmarshal([]byte(rescanFindings), &report.RescanFindings); err != nil {
			return report, err
		}
	}
	return report, nil
}

// DependencyScanGate checks every matrix variant of the nominated job.
// Missing, skipped, or nonempty reports are never treated as clean.
func (s *Store) DependencyScanGate(ctx context.Context, pipelineID int64, requiredJob, source string, now time.Time, interval time.Duration) (reason string, waiting bool, err error) {
	rows, err := s.db.QueryContext(ctx, `SELECT j.name, j.matrix_key, j.status, j.exit_code,
		COALESCE(d.package_count, 0), COALESCE(d.finding_count, 0), COALESCE(r.job_id, 0),
		COALESCE(r.source, ''), COALESCE(r.status, ''), COALESCE(r.checked_at, ''), COALESCE(r.finding_count, 0)
		FROM jobs j LEFT JOIN dependency_reports d ON `+dependencyReportAttempt+`
		LEFT JOIN dependency_rescans r ON r.job_id = d.job_id WHERE j.pipeline_id = ?`, pipelineID)
	if err != nil {
		return "", false, err
	}
	defer rows.Close()
	staleAt := fixedUTC(now.Add(-interval))
	found := false
	for rows.Next() {
		var name, matrix, status, rescanSource, rescanStatus, checkedAt string
		var exitCode, packages, findings, rescanFindings int
		var rescanJobID int64
		if err := rows.Scan(&name, &matrix, &status, &exitCode, &packages, &findings, &rescanJobID,
			&rescanSource, &rescanStatus, &checkedAt, &rescanFindings); err != nil {
			return "", false, err
		}
		if matrix != "" {
			name = strings.TrimSuffix(name, " ("+matrix+")")
		}
		if name != requiredJob {
			continue
		}
		found = true
		if findings > 0 {
			return "required dependency scan found vulnerabilities", false, nil
		}
		if status != "success" || exitCode != 0 || packages == 0 {
			return "required dependency scan did not produce a complete, successful report", false, nil
		}
		if source == "" {
			continue
		}
		if rescanJobID == 0 {
			return "required dependency report has no stored inventory for advisory rescan", false, nil
		}
		if rescanSource == source && rescanFindings > 0 {
			return "required dependency advisory rescan found vulnerabilities", false, nil
		}
		if rescanSource != source || rescanStatus != "complete" || checkedAt <= staleAt {
			waiting = true
		}
	}
	if err := rows.Err(); err != nil {
		return "", false, err
	}
	if !found {
		return "required dependency scan job is missing", false, nil
	}
	return "", waiting, nil
}

func (s *Store) PruneDependencyReports(ctx context.Context, before time.Time) (int64, error) {
	result, err := s.db.ExecContext(ctx, `DELETE FROM dependency_reports WHERE created_at < ? AND job_id IN (
		SELECT j.id FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
		WHERE p.status IN ('success', 'failure', 'canceled')
		AND NOT EXISTS (SELECT 1 FROM merge_queue_entries q
		    WHERE q.pipeline_id = p.id AND q.`+activeMergeQueueEntry+`))`, fixedUTC(before))
	if err != nil {
		return 0, err
	}
	return result.RowsAffected()
}
