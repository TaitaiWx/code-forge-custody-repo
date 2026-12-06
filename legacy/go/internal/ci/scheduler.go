package ci

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"log/slog"
	"slices"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

const maxScheduleLookback = 24 * time.Hour

// StartScheduler starts scheduled workflows on a minute tick. A workflow can
// opt in to one catch-up run for its latest missed occurrence.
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
	repos, err := e.st.ListCISchedulableRepos(ctx)
	if err != nil {
		slog.Warn("ci: list repositories for scheduler", "err", err)
		return
	}
	for _, repo := range repos {
		if ctx.Err() != nil {
			return
		}
		e.checkRepoSchedule(ctx, repo, now)
	}
}

func (e *Engine) checkRepoSchedule(ctx context.Context, repo *store.Repo, now time.Time) {
	branches, err := e.git.Branches(repo.OwnerUsername, repo.Name)
	if err != nil {
		return
	}
	var headSHA string
	for _, branch := range branches {
		if branch.Name == repo.DefaultBranch {
			headSHA = branch.Commit
			break
		}
	}
	if headSHA == "" {
		return
	}
	candidates := CandidateWorkflowPaths(e.git.ListDir(repo.OwnerUsername, repo.Name, headSHA, ".github/workflows"))
	for _, workflowPath := range candidates {
		data, err := e.git.Blob(repo.OwnerUsername, repo.Name, headSHA, workflowPath)
		if err != nil {
			continue
		}
		wf, err := ParseWorkflow(data)
		if err != nil {
			continue
		}
		schedules := extractSchedules(wf.On)
		if len(schedules) == 0 {
			continue
		}
		if err := e.scheduleWorkflow(ctx, repo, headSHA, workflowPath, wf, schedules, now); err != nil {
			slog.Warn("ci: schedule workflow", "repo_id", repo.ID, "workflow", workflowPath, "err", err)
		}
	}
}

func (e *Engine) scheduleWorkflow(ctx context.Context, repo *store.Repo, head, path string,
	wf *Workflow, schedules []string, now time.Time) error {
	minute := now.UTC().Truncate(time.Minute)
	first := minute
	var configuration string
	if wf.ScheduleCatchUp {
		// A new definition starts at the current minute. It cannot apply its
		// schedule retroactively to a window evaluated under another policy.
		revision, err := e.git.LastPathChange(ctx, repo.OwnerUsername, repo.Name, head, path)
		if err != nil {
			return err
		}
		hash := sha256.Sum256([]byte(repo.OwnerUsername + "\x00" + repo.DefaultBranch + "\x00" + revision))
		configuration = hex.EncodeToString(hash[:])
		checked, err := e.st.ScheduleCheckpoint(ctx, repo.ID, path, configuration)
		if err != nil {
			return err
		}
		if checked.IsZero() {
			if err := e.st.AdvanceScheduleCheckpoint(ctx, repo.ID, path, configuration, minute.Add(-time.Minute)); err != nil {
				return err
			}
		} else {
			if !checked.Before(minute) {
				return nil
			}
			first = checked.Add(time.Minute)
			if limit := minute.Add(-maxScheduleLookback); first.Before(limit) {
				first = limit
			}
		}
	}
	if due, ok := latestSchedule(schedules, first, minute); ok {
		pid, err := e.queueWorkflow(ctx, store.Pipeline{
			RepoID: repo.ID, CommitSHA: head, Ref: repo.DefaultBranch, Workflow: path, Trigger: "schedule",
		}, wf, &due)
		if err != nil {
			return err
		}
		if pid > 0 {
			slog.Info("ci: scheduled trigger", "repo_id", repo.ID, "workflow", path, "pipeline", pid,
				"scheduled_for", due, "caught_up", due.Before(minute))
		}
	}
	if !wf.ScheduleCatchUp {
		return nil
	}
	return e.st.AdvanceScheduleCheckpoint(ctx, repo.ID, path, configuration, minute)
}

func latestSchedule(schedules []string, first, last time.Time) (time.Time, bool) {
	for at := last; !at.Before(first); at = at.Add(-time.Minute) {
		if slices.ContainsFunc(schedules, func(expr string) bool { return cronMatches(expr, at) }) {
			return at, true
		}
	}
	return time.Time{}, false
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
