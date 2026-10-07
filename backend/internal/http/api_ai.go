package http

import (
	"encoding/json"
	"errors"
	"net/http"
	"path"
	"strconv"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/ai"
	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- AI ---

func (h *Handler) handleAIStatus(w http.ResponseWriter, r *http.Request) {
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"enabled": h.AI != nil && h.AI.Enabled(),
		"model":   modelOrEmpty(h.AI),
	})
}

func modelOrEmpty(p *ai.Provider) string {
	if p == nil {
		return ""
	}
	return p.Model()
}

func (h *Handler) handleAIReviewPR(w http.ResponseWriter, r *http.Request) {
	if h.AI == nil || !h.AI.Enabled() {
		httpx.WriteError(w, http.StatusServiceUnavailable, "AI not configured")
		return
	}
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	cd, err := h.Git.Compare(repo.OwnerUsername, repo.Name, pr.TargetBranch, pr.SourceBranch)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	// Concatenate file diffs into one unified blob for the model.
	var diff strings.Builder
	for _, f := range cd.Files {
		diff.WriteString("diff --git a/" + f.From + " b/" + f.To + "\n")
		diff.WriteString(f.Patch)
		diff.WriteString("\n")
	}
	comments, err := h.AI.ReviewPR(r.Context(), pr.Title, pr.Description, diff.String())
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	// Persist as PR review comments authored by the current user.
	u := auth.FromContext(r.Context())
	out := []httpx.ReviewDTO{}
	for _, c := range comments {
		body := "**🤖 AI review** [" + c.Severity + "]\n\n" + c.Body
		stored, err := h.Store.AddReviewComment(r.Context(), pr.ID, u.ID, c.File, c.Line, "new", body)
		if err != nil {
			continue
		}
		out = append(out, httpx.ReviewDTO{
			ID: stored.ID, Author: stored.AuthorName, File: stored.File,
			Line: stored.Line, Side: stored.Side, Body: stored.Body,
			CreatedAt: stored.CreatedAt.Format("2006-01-02T15:04:05Z"),
		})
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"comments": out, "model": h.AI.Model()})
}

type aiExplainReq struct {
	Language string `json:"language"`
	Code     string `json:"code"`
}

func (h *Handler) handleAIExplain(w http.ResponseWriter, r *http.Request) {
	if h.AI == nil || !h.AI.Enabled() {
		httpx.WriteError(w, http.StatusServiceUnavailable, "AI not configured")
		return
	}
	var req aiExplainReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if len(req.Code) == 0 {
		httpx.WriteError(w, http.StatusBadRequest, "code required")
		return
	}
	if len(req.Code) > 20000 {
		req.Code = req.Code[:20000] + "\n... (truncated)"
	}
	out, err := h.AI.ExplainCode(r.Context(), req.Language, req.Code)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"explanation": out, "model": h.AI.Model()})
}

func (h *Handler) handleAIDiagnosePipeline(w http.ResponseWriter, r *http.Request) {
	if h.AI == nil || !h.AI.Enabled() {
		httpx.WriteError(w, http.StatusServiceUnavailable, "AI not configured")
		return
	}
	_, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	pid, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	pipe, err := h.Store.GetPipeline(r.Context(), pid)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "pipeline not found")
		return
	}
	jobs, _ := h.Store.ListJobs(r.Context(), pid)
	var summary strings.Builder
	summary.WriteString("Status: " + pipe.Status + " · Ref: " + pipe.Ref + " · Commit: " + pipe.CommitSHA[:7] + "\n")
	for _, j := range jobs {
		summary.WriteString("- " + j.Name + ": " + j.Status + " (exit " + strconv.Itoa(j.ExitCode) + ")\n")
	}
	// Tail of the first failed job's logs.
	var logTail strings.Builder
	for _, j := range jobs {
		if j.Status == "failure" {
			logs, _ := h.Store.ListJobLogs(r.Context(), j.ID, 0)
			start := 0
			if len(logs) > 100 {
				start = len(logs) - 100
			}
			for _, l := range logs[start:] {
				logTail.WriteString("[" + l.Stream + "] " + l.Line + "\n")
			}
			break
		}
	}
	if logTail.Len() == 0 {
		httpx.WriteError(w, http.StatusBadRequest, "no failed job to diagnose")
		return
	}
	out, err := h.AI.DiagnosePipeline(r.Context(), summary.String(), logTail.String())
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"diagnosis": out, "model": h.AI.Model()})
}

type aiCommitMsgReq struct {
	Diff string `json:"diff"`
}

func (h *Handler) handleAICommitMessage(w http.ResponseWriter, r *http.Request) {
	if h.AI == nil || !h.AI.Enabled() {
		httpx.WriteError(w, http.StatusServiceUnavailable, "AI not configured")
		return
	}
	var req aiCommitMsgReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	out, err := h.AI.SuggestCommitMessage(r.Context(), req.Diff)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"message": out, "model": h.AI.Model()})
}

// --- AI: stale PR nudge ---
//
//   POST /api/repos/{owner}/{name}/prs/{number}/ai-nudge
//        body: {lang?: "zh"|"en"}
//        resp: {headline, blocked_on, review_comment, nudge_message,
//               next_action, stats: {...}, model}
//
// Gathers the PR's age, idle time, reviewer states, diff size and latest CI
// status server-side, then asks the model what the PR is blocked on and to
// draft a review comment plus a chat nudge. Nothing is persisted — the UI
// lets the user copy/post the drafts.

type aiLangReq struct {
	Lang string `json:"lang"`
}

type stalePRStats struct {
	DaysOpen      int                  `json:"days_open"`
	DaysIdle      int                  `json:"days_idle"`
	Reviewers     []ai.PRReviewerState `json:"reviewers"`
	CommentCount  int                  `json:"comment_count"`
	FilesChanged  int                  `json:"files_changed"`
	Additions     int                  `json:"additions"`
	Deletions     int                  `json:"deletions"`
	PipelineState string               `json:"pipeline_state,omitempty"`
}

func (h *Handler) handleAINudgePR(w http.ResponseWriter, r *http.Request) {
	if h.AI == nil || !h.AI.Enabled() {
		httpx.WriteError(w, http.StatusServiceUnavailable, "AI not configured")
		return
	}
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	if pr.State != "open" {
		httpx.WriteError(w, http.StatusBadRequest, "PR is not open")
		return
	}
	var req aiLangReq
	if r.ContentLength != 0 {
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			httpx.WriteError(w, http.StatusBadRequest, "invalid json")
			return
		}
	}
	ctx := r.Context()
	now := time.Now().UTC()

	in := ai.StalePRInput{
		Repo: repo.OwnerUsername + "/" + repo.Name, Number: pr.Number,
		Title: pr.Title, Description: pr.Description, Author: pr.AuthorName,
		SourceBranch: pr.SourceBranch, TargetBranch: pr.TargetBranch,
		IsDraft: pr.IsDraft, Lang: req.Lang,
		Reviewers: []ai.PRReviewerState{},
	}
	last, lastWhat := pr.UpdatedAt, "PR updated"
	if pr.CreatedAt.After(last) {
		last, lastWhat = pr.CreatedAt, "PR opened"
	}
	bump := func(t time.Time, what string) {
		if t.After(last) {
			last, lastWhat = t, what
		}
	}
	if cs, err := h.Store.ListPRComments(ctx, pr.ID); err == nil {
		in.CommentCount = len(cs)
		for _, c := range cs {
			bump(c.CreatedAt, "comment by @"+c.AuthorName)
		}
	}
	if rcs, err := h.Store.ListReviewComments(ctx, pr.ID); err == nil {
		for _, c := range rcs {
			bump(c.CreatedAt, "inline review comment by @"+c.AuthorName+" on "+c.File)
		}
	}
	if revs, err := h.Store.ListPRReviews(ctx, pr.ID); err == nil {
		for _, rv := range revs {
			if t, err := time.Parse(time.RFC3339, rv.SubmittedAt); err == nil {
				bump(t, "review submitted ("+rv.Verdict+")")
			}
		}
	}
	if rs, err := h.Store.ListReviewers(ctx, pr.ID); err == nil {
		for _, rv := range rs {
			in.Reviewers = append(in.Reviewers, ai.PRReviewerState{Username: rv.Username, State: rv.State})
			bump(rv.RequestedAt, "review requested from @"+rv.Username)
			if rv.DecidedAt != nil {
				bump(*rv.DecidedAt, "@"+rv.Username+" "+rv.State)
			}
		}
	}
	in.DaysOpen = int(now.Sub(pr.CreatedAt).Hours() / 24)
	in.DaysIdle = int(now.Sub(last).Hours() / 24)
	in.LastActivity = lastWhat

	// Diff stats + CI state are best-effort: a PR whose branch was deleted
	// can still be nudged, the model just gets less context.
	if cd, err := h.Git.Compare(repo.OwnerUsername, repo.Name, pr.TargetBranch, pr.SourceBranch); err == nil {
		for _, f := range cd.Files {
			p := f.To
			if p == "" {
				p = f.From
			}
			in.FilesChanged = append(in.FilesChanged, p)
			add, del := patchLineCounts(f.Patch)
			in.Additions += add
			in.Deletions += del
		}
		if ps, err := h.Store.ListPipelinesForCommit(ctx, repo.ID, cd.HeadSHA); err == nil && len(ps) > 0 {
			in.PipelineState = ps[0].Status
		}
	}

	out, err := h.AI.NudgeStalePR(ctx, in)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if u := auth.FromContext(ctx); u != nil {
		h.Store.RecordActivity(ctx, repo.ID, u.ID, "ai.pr_nudge",
			map[string]any{"pr": pr.Number, "days_idle": in.DaysIdle})
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"headline":       out.Headline,
		"blocked_on":     out.BlockedOn,
		"review_comment": out.ReviewComment,
		"nudge_message":  out.NudgeMessage,
		"next_action":    out.NextAction,
		"stats": stalePRStats{
			DaysOpen: in.DaysOpen, DaysIdle: in.DaysIdle, Reviewers: in.Reviewers,
			CommentCount: in.CommentCount, FilesChanged: len(in.FilesChanged),
			Additions: in.Additions, Deletions: in.Deletions, PipelineState: in.PipelineState,
		},
		"model": h.AI.Model(),
	})
}

// patchLineCounts counts added/removed lines in a unified diff, ignoring the
// ---/+++ file headers.
func patchLineCounts(patch string) (add, del int) {
	for _, line := range strings.Split(patch, "\n") {
		switch {
		case strings.HasPrefix(line, "+++"), strings.HasPrefix(line, "---"):
		case strings.HasPrefix(line, "+"):
			add++
		case strings.HasPrefix(line, "-"):
			del++
		}
	}
	return add, del
}

// --- AI: risk files ---
//
//   POST /api/repos/{owner}/{name}/ai/risk-files
//        body: {days?: 1..365 (default 90), lang?: "zh"|"en"}
//        resp: {headline, picks: [{path, why_risky, refactor_suggestion}],
//               files: [{path, commits, authors, has_test_pair, last_modified}],
//               lookback_days, model}
//
// Churn is computed server-side from the default branch; each hot file is
// checked for a sibling test file. The model then picks the riskiest ones.

type aiRiskFilesReq struct {
	Days int    `json:"days"`
	Lang string `json:"lang"`
}

const (
	riskFilesMaxCommits = 2000
	riskFilesTopN       = 20
)

func (h *Handler) handleAIRiskFiles(w http.ResponseWriter, r *http.Request) {
	if h.AI == nil || !h.AI.Enabled() {
		httpx.WriteError(w, http.StatusServiceUnavailable, "AI not configured")
		return
	}
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	var req aiRiskFilesReq
	if r.ContentLength != 0 {
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			httpx.WriteError(w, http.StatusBadRequest, "invalid json")
			return
		}
	}
	if req.Days <= 0 {
		req.Days = 90
	}
	if req.Days > 365 {
		req.Days = 365
	}
	files := []ai.RiskFileInput{}
	if empty, _ := h.Git.IsEmpty(repo.OwnerUsername, repo.Name); !empty {
		since := time.Now().UTC().AddDate(0, 0, -req.Days)
		churn, err := h.Git.FileChurn(repo.OwnerUsername, repo.Name, repo.DefaultBranch, since, riskFilesMaxCommits)
		if err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, err.Error())
			return
		}
		for _, c := range churn {
			if len(files) >= riskFilesTopN {
				break
			}
			if shouldSkipPath(c.Path) || isTestPath(c.Path) {
				continue
			}
			// Drop files deleted since — refactoring them is moot.
			if _, exists := h.Git.FindFile(repo.OwnerUsername, repo.Name, repo.DefaultBranch, c.Path); !exists {
				continue
			}
			files = append(files, ai.RiskFileInput{
				Path: c.Path, Commits: c.Commits, Authors: c.Authors,
				HasTestPair:  h.hasTestPair(repo, c.Path),
				LastModified: c.LastModified.Format("2006-01-02"),
			})
		}
	}
	if len(files) == 0 {
		httpx.WriteJSON(w, http.StatusOK, map[string]any{
			"headline":      "Not enough commit history in the window to assess risk.",
			"picks":         []ai.RiskPick{},
			"files":         files,
			"lookback_days": req.Days,
			"model":         h.AI.Model(),
		})
		return
	}
	report, err := h.AI.RankRiskFiles(r.Context(), repo.OwnerUsername+"/"+repo.Name, req.Days, files, req.Lang)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if u := auth.FromContext(r.Context()); u != nil {
		h.Store.RecordActivity(r.Context(), repo.ID, u.ID, "ai.risk_files",
			map[string]any{"days": req.Days, "files": len(files), "picks": len(report.Picks)})
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"headline":      report.Headline,
		"picks":         report.Picks,
		"files":         files,
		"lookback_days": req.Days,
		"model":         h.AI.Model(),
	})
}

// isTestPath reports whether p looks like a test file in a common ecosystem.
func isTestPath(p string) bool {
	base := path.Base(p)
	lower := strings.ToLower(base)
	switch {
	case strings.HasSuffix(lower, "_test.go"),
		strings.Contains(lower, ".test."), strings.Contains(lower, ".spec."),
		strings.HasPrefix(lower, "test_") && strings.HasSuffix(lower, ".py"),
		strings.HasSuffix(lower, "_test.py"),
		strings.HasSuffix(base, "Test.java"), strings.HasSuffix(base, "Tests.java"),
		strings.HasSuffix(base, "Test.kt"):
		return true
	}
	for _, seg := range strings.Split(path.Dir(p), "/") {
		if seg == "__tests__" || seg == "tests" || seg == "test" {
			return true
		}
	}
	return false
}

// testPairCandidates lists conventional locations of p's test counterpart.
func testPairCandidates(p string) []string {
	dir, base := path.Split(p)
	ext := path.Ext(base)
	stem := strings.TrimSuffix(base, ext)
	switch ext {
	case ".go":
		return []string{dir + stem + "_test.go"}
	case ".py":
		return []string{dir + "test_" + stem + ".py", dir + stem + "_test.py", dir + "tests/test_" + stem + ".py"}
	case ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs":
		out := []string{}
		for _, kind := range []string{".test", ".spec"} {
			out = append(out, dir+stem+kind+ext, dir+"__tests__/"+stem+kind+ext)
		}
		return append(out, dir+"__tests__/"+stem+ext)
	case ".java", ".kt":
		cands := []string{dir + stem + "Test" + ext}
		if strings.Contains(dir, "src/main/") {
			cands = append(cands, strings.Replace(dir, "src/main/", "src/test/", 1)+stem+"Test"+ext)
		}
		return cands
	case ".rs":
		return []string{dir + "tests/" + stem + ".rs"}
	case ".rb":
		return []string{strings.Replace(dir, "lib/", "spec/", 1) + stem + "_spec.rb"}
	}
	return nil
}

func (h *Handler) hasTestPair(repo *store.Repo, p string) bool {
	for _, c := range testPairCandidates(p) {
		if _, ok := h.Git.FindFile(repo.OwnerUsername, repo.Name, repo.DefaultBranch, c); ok {
			return true
		}
	}
	return false
}

// --- Labels ---

type labelDTO struct {
	ID          int64  `json:"id"`
	Name        string `json:"name"`
	Color       string `json:"color"`
	Description string `json:"description"`
}

func toLabelDTO(l *store.Label) labelDTO {
	return labelDTO{ID: l.ID, Name: l.Name, Color: l.Color, Description: l.Description}
}

func (h *Handler) handleListLabels(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	ls, err := h.Store.ListLabels(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]labelDTO, 0, len(ls))
	for _, l := range ls {
		out = append(out, toLabelDTO(l))
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type createLabelReq struct {
	Name        string `json:"name"`
	Color       string `json:"color"`
	Description string `json:"description"`
}

func (h *Handler) handleCreateLabel(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	var req createLabelReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	id, err := h.Store.CreateLabel(r.Context(), repo.ID, req.Name, req.Color, req.Description)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id})
}

func (h *Handler) handleDeleteLabel(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	if err := h.Store.DeleteLabel(r.Context(), repo.ID, id); err != nil {
		httpx.WriteError(w, http.StatusNotFound, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

type setLabelsReq struct {
	LabelIDs []int64 `json:"label_ids"`
}

func (h *Handler) handleSetIssueLabels(w http.ResponseWriter, r *http.Request) {
	issue, repo, ok := h.LoadIssue(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	var req setLabelsReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.Store.SetIssueLabels(r.Context(), issue.ID, req.LabelIDs); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) handleSetPRLabels(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	var req setLabelsReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.Store.SetPRLabels(r.Context(), pr.ID, req.LabelIDs); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

// --- Milestones ---

type milestoneDTO struct {
	ID          int64   `json:"id"`
	Title       string  `json:"title"`
	Description string  `json:"description"`
	State       string  `json:"state"`
	DueAt       *string `json:"due_at,omitempty"`
	CreatedAt   string  `json:"created_at"`
}

func toMilestoneDTO(m *store.Milestone) milestoneDTO {
	d := milestoneDTO{
		ID: m.ID, Title: m.Title, Description: m.Description, State: m.State,
		CreatedAt: m.CreatedAt.Format("2006-01-02T15:04:05Z"),
	}
	if m.DueAt != nil {
		s := m.DueAt.Format("2006-01-02T15:04:05Z")
		d.DueAt = &s
	}
	return d
}

func (h *Handler) handleListMilestones(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	state := r.URL.Query().Get("state")
	ms, err := h.Store.ListMilestones(r.Context(), repo.ID, state)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]milestoneDTO, 0, len(ms))
	for _, m := range ms {
		out = append(out, toMilestoneDTO(m))
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type createMilestoneReq struct {
	Title       string `json:"title"`
	Description string `json:"description"`
	DueAt       string `json:"due_at"` // RFC3339 or empty
}

func (h *Handler) handleCreateMilestone(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	var req createMilestoneReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	var dueAt *time.Time
	if req.DueAt != "" {
		if t, err := time.Parse(time.RFC3339, req.DueAt); err == nil {
			dueAt = &t
		}
	}
	id, err := h.Store.CreateMilestone(r.Context(), repo.ID, req.Title, req.Description, dueAt)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id})
}

// --- Reviewers ---

type reviewerDTO struct {
	UserID    int64   `json:"user_id"`
	Username  string  `json:"username"`
	State     string  `json:"state"`
	DecidedAt *string `json:"decided_at,omitempty"`
}

func (h *Handler) handleListReviewers(w http.ResponseWriter, r *http.Request) {
	pr, _, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	rs, err := h.Store.ListReviewers(r.Context(), pr.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]reviewerDTO, 0, len(rs))
	for _, rv := range rs {
		d := reviewerDTO{UserID: rv.UserID, Username: rv.Username, State: rv.State}
		if rv.DecidedAt != nil {
			s := rv.DecidedAt.Format("2006-01-02T15:04:05Z")
			d.DecidedAt = &s
		}
		out = append(out, d)
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type requestReviewerReq struct {
	Username string `json:"username"`
}

func (h *Handler) handleRequestReviewer(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	var req requestReviewerReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	rev, err := h.Store.GetUserByUsername(r.Context(), req.Username)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "user not found")
		return
	}
	if err := h.Store.RequestReviewer(r.Context(), pr.ID, rev.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Store.Notify(r.Context(), rev.ID, &repo.ID, "review_requested",
		"Review requested on PR #"+strconv.Itoa(pr.Number)+": "+pr.Title,
		"/"+repo.OwnerUsername+"/"+repo.Name+"/prs/"+strconv.Itoa(pr.Number))
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) handleRemoveReviewer(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	uid, err := strconv.ParseInt(chi.URLParam(r, "user_id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid user_id")
		return
	}
	if err := h.Store.RemoveReviewer(r.Context(), pr.ID, uid); err != nil {
		httpx.WriteError(w, http.StatusNotFound, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

type reviewActionReq struct {
	Action string `json:"action"` // "approve" | "request_changes"
}

func (h *Handler) handleReviewerAction(w http.ResponseWriter, r *http.Request) {
	pr, _, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	var req reviewActionReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	state := "approved"
	if req.Action == "request_changes" {
		state = "changes_requested"
	}
	if err := h.Store.SetReviewerState(r.Context(), pr.ID, u.ID, state); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

// --- CI secrets ---

type secretDTO struct {
	ID        int64  `json:"id"`
	Name      string `json:"name"`
	UpdatedAt string `json:"updated_at"`
}

func (h *Handler) handleListSecrets(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepo(repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "admin only")
		return
	}
	ss, err := h.Store.ListSecrets(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]secretDTO, 0, len(ss))
	for _, s := range ss {
		out = append(out, secretDTO{ID: s.ID, Name: s.Name, UpdatedAt: s.UpdatedAt.Format("2006-01-02T15:04:05Z")})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type putSecretReq struct {
	Name  string `json:"name"`
	Value string `json:"value"`
}

func (h *Handler) handlePutSecret(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepo(repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "admin only")
		return
	}
	var req putSecretReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if !validSecretName(req.Name) {
		httpx.WriteError(w, http.StatusBadRequest, "name must be UPPER_SNAKE_CASE")
		return
	}
	if h.SecretKey == nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "secret key not configured")
		return
	}
	enc, err := store.EncryptSecret(h.SecretKey, req.Value)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	id, err := h.Store.PutSecret(r.Context(), repo.ID, req.Name, enc)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"id": id})
}

func (h *Handler) handleDeleteSecret(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepo(repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "admin only")
		return
	}
	name := chi.URLParam(r, "secret_name")
	if err := h.Store.DeleteSecret(r.Context(), repo.ID, name); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func validSecretName(name string) bool {
	if name == "" || len(name) > 64 {
		return false
	}
	for _, c := range name {
		switch {
		case c >= 'A' && c <= 'Z', c >= '0' && c <= '9', c == '_':
		default:
			return false
		}
	}
	return true
}

// --- Watch + Notifications ---

func (h *Handler) handleWatchStatus(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	uid := int64(0)
	if u != nil {
		uid = u.ID
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"watching": h.Store.IsWatching(r.Context(), uid, repo.ID)})
}

func (h *Handler) handleWatch(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if err := h.Store.Watch(r.Context(), u.ID, repo.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"watching": true})
}

func (h *Handler) handleUnwatch(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if err := h.Store.Unwatch(r.Context(), u.ID, repo.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"watching": false})
}

func (h *Handler) handleListNotifications(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	unreadOnly := r.URL.Query().Get("unread") == "1"
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	ns, err := h.Store.ListNotifications(r.Context(), u.ID, unreadOnly, limit)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]map[string]any, 0, len(ns))
	for _, n := range ns {
		row := map[string]any{
			"id": n.ID, "kind": n.Kind, "summary": n.Summary, "url": n.URL,
			"created_at": n.CreatedAt.Format("2006-01-02T15:04:05Z"),
			"read_at":    nil,
		}
		if n.ReadAt != nil {
			row["read_at"] = n.ReadAt.Format("2006-01-02T15:04:05Z")
		}
		if n.RepoID != nil {
			row["repo_id"] = *n.RepoID
		}
		out = append(out, row)
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) handleUnreadCount(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"unread": h.Store.UnreadNotificationCount(r.Context(), u.ID)})
}

func (h *Handler) handleMarkRead(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	if err := h.Store.MarkNotificationRead(r.Context(), u.ID, id); err != nil {
		httpx.WriteError(w, http.StatusNotFound, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) handleMarkAllRead(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if err := h.Store.MarkAllNotificationsRead(r.Context(), u.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}
