package ci

import (
	"context"
	"log/slog"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

// StartScheduler runs a goroutine that ticks every minute, walks every repo,
// and triggers any workflow whose `on: schedule:` cron matches the current minute.
//
// Skipped if the workflow file is missing or has no schedule triggers. Per-repo
// per-schedule de-dup is enforced via the scheduled_runs table.
func (e *Engine) StartScheduler(ctx context.Context) {
	go func() {
		t := time.NewTicker(60 * time.Second)
		defer t.Stop()
		// First tick after 5s so a fresh server with new repos doesn't wait a full minute.
		first := time.NewTimer(5 * time.Second)
		defer first.Stop()
		for {
			select {
			case <-ctx.Done():
				return
			case <-first.C:
				e.runSchedulerOnce(ctx)
			case <-t.C:
				e.runSchedulerOnce(ctx)
			}
		}
	}()
}

func (e *Engine) runSchedulerOnce(ctx context.Context) {
	now := time.Now().UTC()
	users, err := e.st.ListUsers(ctx)
	if err != nil {
		return
	}
	for _, u := range users {
		repos, err := e.st.ListReposByOwner(ctx, u.ID)
		if err != nil {
			continue
		}
		for _, repo := range repos {
			if repo.IsArchived {
				continue
			}
			e.checkRepoSchedule(ctx, repo, now)
		}
	}
}

func (e *Engine) checkRepoSchedule(ctx context.Context, repo *store.Repo, now time.Time) {
	// Resolve default branch HEAD.
	branches, err := e.git.Branches(repo.OwnerUsername, repo.Name)
	if err != nil {
		return
	}
	var headSHA string
	for _, b := range branches {
		if b.Name == repo.DefaultBranch {
			headSHA = b.Commit
			break
		}
	}
	if headSHA == "" {
		return
	}
	// Load workflow.
	candidates := []string{".forge/workflow.yaml", ".forge/workflow.yml"}
	var data []byte
	for _, p := range candidates {
		if b, err := e.git.Blob(repo.OwnerUsername, repo.Name, headSHA, p); err == nil {
			data = b
			break
		}
	}
	if data == nil {
		return
	}
	wf, err := ParseWorkflow(data)
	if err != nil {
		return
	}
	schedules := extractSchedules(wf.On)
	for _, expr := range schedules {
		if !cronMatches(expr, now) {
			continue
		}
		// De-dup: did we already fire this minute for this (repo, expr)?
		if e.scheduledAlreadyRan(ctx, repo.ID, expr, now) {
			continue
		}
		_ = e.markScheduledRan(ctx, repo.ID, expr, now)
		if pid, err := e.TriggerScheduled(ctx, repo, "refs/heads/"+repo.DefaultBranch, headSHA); err == nil && pid > 0 {
			slog.Info("ci: scheduled trigger", "repo", repo.OwnerUsername+"/"+repo.Name, "cron", expr, "pipeline", pid)
		}
	}
}

func (e *Engine) scheduledAlreadyRan(ctx context.Context, repoID int64, expr string, now time.Time) bool {
	// Previously this reached into store.DB() with a raw SQL string.
	// Replaced with a named store method (GetScheduledRunLastAt) so the
	// dependency on the store layer is visible in `PipelineStore` and
	// unit-testable.
	t, err := e.st.GetScheduledRunLastAt(ctx, repoID, expr)
	if err != nil {
		// ErrNoScheduledRun (or any other read failure) → treat as
		// "hasn't fired in this minute, please fire". Same semantics as
		// the old raw-SQL path which fell through on any scan error.
		return false
	}
	return t.UTC().Truncate(time.Minute).Equal(now.UTC().Truncate(time.Minute))
}

func (e *Engine) markScheduledRan(ctx context.Context, repoID int64, expr string, now time.Time) error {
	return e.st.UpsertScheduledRunLastAt(ctx, repoID, expr, now)
}

// extractSchedules pulls cron expressions from the workflow's `on:` field.
//
//	on: { schedule: [ { cron: '*/5 * * * *' }, ... ] }
//	on: { schedule: { cron: '0 * * * *' } }
func extractSchedules(on any) []string {
	m, ok := on.(map[string]any)
	if !ok {
		return nil
	}
	sched, ok := m["schedule"]
	if !ok {
		return nil
	}
	var out []string
	switch v := sched.(type) {
	case []any:
		for _, e := range v {
			if mm, ok := e.(map[string]any); ok {
				if c, ok := mm["cron"].(string); ok {
					out = append(out, c)
				}
			}
		}
	case map[string]any:
		if c, ok := v["cron"].(string); ok {
			out = append(out, c)
		}
	}
	return out
}

// cronMatches returns true if the cron expression matches the given time.
// Supports the standard 5-field syntax: minute hour dom month dow.
// Supported atoms per field: '*', N, N-M, N-M/S, */S, comma-separated combinations.
func cronMatches(expr string, t time.Time) bool {
	fields := strings.Fields(expr)
	if len(fields) != 5 {
		return false
	}
	min, hour, dom, month, dow := fields[0], fields[1], fields[2], fields[3], fields[4]
	if !cronFieldMatches(min, t.Minute(), 0, 59) {
		return false
	}
	if !cronFieldMatches(hour, t.Hour(), 0, 23) {
		return false
	}
	if !cronFieldMatches(dom, t.Day(), 1, 31) {
		return false
	}
	if !cronFieldMatches(month, int(t.Month()), 1, 12) {
		return false
	}
	if !cronFieldMatches(dow, int(t.Weekday()), 0, 6) {
		return false
	}
	return true
}

func cronFieldMatches(field string, value, min, max int) bool {
	for _, atom := range strings.Split(field, ",") {
		atom = strings.TrimSpace(atom)
		if cronAtomMatches(atom, value, min, max) {
			return true
		}
	}
	return false
}

func cronAtomMatches(atom string, value, min, max int) bool {
	step := 1
	if i := strings.Index(atom, "/"); i >= 0 {
		s, err := atoi(atom[i+1:])
		if err != nil || s <= 0 {
			return false
		}
		step = s
		atom = atom[:i]
	}
	var lo, hi int
	switch {
	case atom == "*":
		lo, hi = min, max
	case strings.Contains(atom, "-"):
		parts := strings.SplitN(atom, "-", 2)
		a, errA := atoi(parts[0])
		b, errB := atoi(parts[1])
		if errA != nil || errB != nil || a < min || b > max || a > b {
			return false
		}
		lo, hi = a, b
	default:
		n, err := atoi(atom)
		if err != nil || n < min || n > max {
			return false
		}
		// Single value: matches only when value == n. (Step on a single value
		// like '5/3' is a non-standard form that we don't support.)
		return value == n
	}
	if value < lo || value > hi {
		return false
	}
	return (value-lo)%step == 0
}

func atoi(s string) (int, error) {
	n := 0
	if s == "" {
		return 0, errInvalidAtom
	}
	for _, c := range s {
		if c < '0' || c > '9' {
			return 0, errInvalidAtom
		}
		n = n*10 + int(c-'0')
	}
	return n, nil
}

var errInvalidAtom = strErr("invalid cron atom")

type strErr string

func (s strErr) Error() string { return string(s) }
