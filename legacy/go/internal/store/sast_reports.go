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

	"github.com/fengwenxuan/forged/internal/sastreport"
)

var ErrSASTReportExists = errors.New("a different SAST report has already been accepted for this job attempt")

type SASTReportSummary struct {
	JobID        int64  `json:"job_id"`
	JobName      string `json:"job_name"`
	JobStatus    string `json:"job_status"`
	Scanner      string `json:"scanner"`
	ScannedFiles int    `json:"scanned_files"`
	Complete     bool   `json:"complete"`
	FindingCount int    `json:"finding_count"`
	CreatedAt    string `json:"created_at"`
}

type SASTReport struct {
	SASTReportSummary
	Findings []sastreport.Finding `json:"findings"`
}

func (s *Store) AddSASTReport(ctx context.Context, jobID int64, runnerToken string, digest [sha256.Size]byte, report sastreport.Report) (bool, error) {
	findings, err := json.Marshal(report.Findings)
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
	result, err := tx.ExecContext(ctx, `INSERT INTO sast_reports
		(job_id, attempt_token_hash, content_digest, scanner, scanned_files, complete, finding_count, findings, created_at)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(job_id) DO UPDATE SET
			attempt_token_hash = excluded.attempt_token_hash, content_digest = excluded.content_digest,
			scanner = excluded.scanner, scanned_files = excluded.scanned_files, complete = excluded.complete,
			finding_count = excluded.finding_count, findings = excluded.findings, created_at = excluded.created_at
		WHERE sast_reports.attempt_token_hash <> excluded.attempt_token_hash`,
		jobID, attempt, hash, report.Scanner, report.ScannedFiles, report.Complete, report.FindingCount, string(findings), nowUTC())
	if err != nil {
		return false, err
	}
	n, err := result.RowsAffected()
	if err != nil {
		return false, err
	}
	if n == 0 {
		var stored string
		if err := tx.QueryRowContext(ctx, "SELECT content_digest FROM sast_reports WHERE job_id = ?", jobID).Scan(&stored); err != nil {
			return false, err
		}
		if stored != hash {
			return false, ErrSASTReportExists
		}
	}
	return n == 1, tx.Commit()
}

const sastReportColumns = `j.id, j.name, j.status, s.scanner, s.scanned_files, s.complete, s.finding_count, s.created_at`
const sastReportAttempt = "s.job_id = j.id AND s.attempt_token_hash = j.runner_token_hash"
const sastReportFrom = " FROM sast_reports s JOIN jobs j ON " + sastReportAttempt

func (r *SASTReportSummary) scanFields() []any {
	return []any{&r.JobID, &r.JobName, &r.JobStatus, &r.Scanner, &r.ScannedFiles, &r.Complete, &r.FindingCount, &r.CreatedAt}
}

func (s *Store) ListSASTReports(ctx context.Context, pipelineID int64) ([]SASTReportSummary, error) {
	rows, err := s.readDB().QueryContext(ctx, "SELECT "+sastReportColumns+sastReportFrom+
		" WHERE j.pipeline_id = ? ORDER BY j.id", pipelineID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []SASTReportSummary{}
	for rows.Next() {
		var report SASTReportSummary
		if err := rows.Scan(report.scanFields()...); err != nil {
			return nil, err
		}
		out = append(out, report)
	}
	return out, rows.Err()
}

func (s *Store) GetSASTReport(ctx context.Context, pipelineID, jobID int64) (SASTReport, error) {
	var report SASTReport
	var findings string
	err := s.readDB().QueryRowContext(ctx, "SELECT "+sastReportColumns+", s.findings"+sastReportFrom+
		" WHERE j.pipeline_id = ? AND j.id = ?", pipelineID, jobID).Scan(append(report.scanFields(), &findings)...)
	if errors.Is(err, sql.ErrNoRows) {
		return report, ErrNotFound
	}
	if err != nil {
		return report, err
	}
	return report, json.Unmarshal([]byte(findings), &report.Findings)
}

// SASTScanGate requires a clean, complete report from each variant of the target job.
func (s *Store) SASTScanGate(ctx context.Context, pipelineID int64, requiredJob string) (string, error) {
	rows, err := s.db.QueryContext(ctx, `SELECT j.name, j.matrix_key, j.status, j.exit_code,
		s.job_id, COALESCE(s.complete, 0), COALESCE(s.finding_count, 0)
		FROM jobs j LEFT JOIN sast_reports s ON `+sastReportAttempt+` WHERE j.pipeline_id = ?
		ORDER BY j.id`, pipelineID)
	if err != nil {
		return "", err
	}
	defer rows.Close()
	found := false
	for rows.Next() {
		var name, matrix, status string
		var reportJob sql.NullInt64
		var complete bool
		var exitCode, findings int
		if err := rows.Scan(&name, &matrix, &status, &exitCode, &reportJob, &complete, &findings); err != nil {
			return "", err
		}
		if matrix != "" {
			name = strings.TrimSuffix(name, " ("+matrix+")")
		}
		if name != requiredJob {
			continue
		}
		found = true
		switch {
		case !reportJob.Valid:
			return "required SAST report is missing", nil
		case status != "success" || exitCode != 0 || !complete:
			return "required SAST scan did not produce a complete, successful report", nil
		case findings > 0:
			return "required SAST scan found issues", nil
		}
	}
	if err := rows.Err(); err != nil {
		return "", err
	}
	if !found {
		return "required SAST scan job is missing", nil
	}
	return "", nil
}

func (s *Store) PruneSASTReports(ctx context.Context, before time.Time) (int64, error) {
	result, err := s.db.ExecContext(ctx, `DELETE FROM sast_reports WHERE created_at < ? AND job_id IN (
		SELECT j.id FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
		WHERE p.status IN ('success', 'failure', 'canceled')
		AND NOT EXISTS (SELECT 1 FROM merge_queue_entries q
		    WHERE q.pipeline_id = p.id AND q.`+activeMergeQueueEntry+`))`, fixedUTC(before))
	if err != nil {
		return 0, err
	}
	return result.RowsAffected()
}
