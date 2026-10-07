package http

import (
	"net/http"
	"sort"
	"time"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// =============================================================================
// Repo insights — the "is this repo alive?" page.
//
//   GET /api/repos/{owner}/{name}/insights
//
// Returns: commits per week (last 52), top contributors (already cached),
// language breakdown, total commits, total contributors, default branch tip.
//
// Cheap reads from cached tables + a single git-log walk (capped at 50k commits).
// =============================================================================

type insightsResp struct {
	CommitsPerWeek  []weeklyBucket      `json:"commits_per_week"`
	TopContributors []store.Contributor `json:"top_contributors"`
	Languages       []languageEntry     `json:"languages"`
	TotalCommits    int                 `json:"total_commits"`
	TotalContribs   int                 `json:"total_contributors"`
	DefaultBranch   string              `json:"default_branch"`
	License         map[string]string   `json:"license,omitempty"`
}

type weeklyBucket struct {
	WeekStart string `json:"week_start"` // ISO date of Monday 00:00 UTC
	Count     int    `json:"count"`
}

type languageEntry struct {
	Lang  string `json:"lang"`
	Bytes int64  `json:"bytes"`
	Pct   int    `json:"pct"`
}

func (h *Handler) handleRepoInsights(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	// Initialize all slice fields to empty (never nil) so the JSON response
	// is always shape-stable for the frontend.
	out := insightsResp{
		DefaultBranch:   repo.DefaultBranch,
		CommitsPerWeek:  []weeklyBucket{},
		TopContributors: []store.Contributor{},
		Languages:       []languageEntry{},
	}

	// Commits per week — walk git log of default branch.
	if empty, _ := h.Git.IsEmpty(repo.OwnerUsername, repo.Name); !empty {
		commits, err := h.Git.Commits(repo.OwnerUsername, repo.Name, repo.DefaultBranch, 50000)
		if err == nil {
			buckets := bucketByWeek(commits, 52)
			out.CommitsPerWeek = buckets
			out.TotalCommits = len(commits)
		}
	}
	// Cached contributor table (refreshed by push hook). Preserve the
	// already-initialized empty slice if the store returns nil (empty repo).
	contribs, _ := h.Store.ListContributors(r.Context(), repo.ID, 200)
	out.TotalContribs = len(contribs)
	if len(contribs) > 10 {
		out.TopContributors = contribs[:10]
	} else if contribs != nil {
		out.TopContributors = contribs
	}
	// Language breakdown.
	if stats, total, err := h.Git.LanguageStats(repo.OwnerUsername, repo.Name, repo.DefaultBranch); err == nil && total > 0 {
		out.Languages = topLanguages(stats, total, 8)
	}
	// License (already cached).
	if spdx, path, err := h.Store.GetRepoLicense(r.Context(), repo.ID); err == nil && spdx != "" {
		out.License = map[string]string{"spdx": spdx, "path": path}
	}

	httpx.WriteJSON(w, http.StatusOK, out)
}

// bucketByWeek groups commits into weeks (Monday-aligned UTC). Returns the
// last `weeks` buckets newest-first reversed to oldest-first so a bar chart
// reads left-to-right as time-flowing.
func bucketByWeek(commits []gitsvc.Commit, weeks int) []weeklyBucket {
	now := time.Now().UTC()
	// Find Monday of this week.
	monday := now.Truncate(24 * time.Hour)
	for monday.Weekday() != time.Monday {
		monday = monday.Add(-24 * time.Hour)
	}
	// Build a slice of weeks-1 weeks behind monday + monday itself = weeks total.
	out := make([]weeklyBucket, weeks)
	for i := 0; i < weeks; i++ {
		ws := monday.Add(-time.Duration(weeks-1-i) * 7 * 24 * time.Hour)
		out[i] = weeklyBucket{WeekStart: ws.Format("2006-01-02"), Count: 0}
	}
	earliest := monday.Add(-time.Duration(weeks-1) * 7 * 24 * time.Hour)
	for _, c := range commits {
		t := c.Timestamp.UTC()
		if t.Before(earliest) {
			break // commits are time-ordered newest-first; we can stop.
		}
		// Find which bucket
		diff := monday.Sub(t.Truncate(24 * time.Hour))
		weekFromNow := int(diff / (7 * 24 * time.Hour))
		if weekFromNow < 0 || weekFromNow >= weeks {
			continue
		}
		idx := weeks - 1 - weekFromNow
		out[idx].Count++
	}
	return out
}

func topLanguages(stats map[string]int64, total int64, n int) []languageEntry {
	out := make([]languageEntry, 0, len(stats))
	for lang, bytes := range stats {
		pct := int(bytes * 100 / total)
		out = append(out, languageEntry{Lang: lang, Bytes: bytes, Pct: pct})
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Bytes > out[j].Bytes })
	if len(out) > n {
		out = out[:n]
	}
	return out
}
