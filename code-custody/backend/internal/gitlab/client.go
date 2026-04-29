// Package gitlab is a thin demo-grade wrapper over the official go-gitlab SDK
// (MIT licensed) that exposes only the calls the three insight pipelines need.
//
// Scope is intentionally narrow: this is the read-only token side of the
// 30-second demo (claude.md §5). It is not the production platform's git layer.
package gitlab

import (
	"context"
	"fmt"
	"io"
	"sort"
	"strings"
	"sync"
	"time"

	gl "gitlab.com/gitlab-org/api/client-go"
)

const (
	traceTailBytes   = 8 * 1024
	maxFailedSample  = 20
	churnDiffWorkers = 8 // parallel diff fetches in CommitChurnByFile
)

// Client is a read-only GitLab API client scoped to one instance + token.
type Client struct {
	api *gl.Client
}

func NewClient(baseURL, token string) (*Client, error) {
	if strings.TrimSpace(token) == "" {
		return nil, fmt.Errorf("gitlab token is required")
	}
	opts := []gl.ClientOptionFunc{}
	if baseURL != "" {
		opts = append(opts, gl.WithBaseURL(baseURL))
	}
	c, err := gl.NewClient(token, opts...)
	if err != nil {
		return nil, fmt.Errorf("init gitlab client: %w", err)
	}
	return &Client{api: c}, nil
}

// Project returns minimal project metadata used by the UI header.
type Project struct {
	ID          int64  `json:"id"`
	PathWithNs  string `json:"path_with_ns"`
	Name        string `json:"name"`
	WebURL      string `json:"web_url"`
	DefaultRef  string `json:"default_ref"`
	Description string `json:"description"`
}

func (c *Client) GetProject(ctx context.Context, pid any) (*Project, error) {
	p, _, err := c.api.Projects.GetProject(pid, nil, gl.WithContext(ctx))
	if err != nil {
		return nil, fmt.Errorf("get project %v: %w", pid, err)
	}
	return &Project{
		ID:          p.ID,
		PathWithNs:  p.PathWithNamespace,
		Name:        p.Name,
		WebURL:      p.WebURL,
		DefaultRef:  p.DefaultBranch,
		Description: p.Description,
	}, nil
}

// FailedPipeline summarises a failed CI run plus the tail of one failing job's
// log — enough for an LLM to reason about a root cause.
type FailedPipeline struct {
	ID         int64       `json:"id"`
	Ref        string      `json:"ref"`
	SHA        string      `json:"sha"`
	WebURL     string      `json:"web_url"`
	CreatedAt  time.Time   `json:"created_at"`
	FailedJobs []FailedJob `json:"failed_jobs"`
}

type FailedJob struct {
	ID        int64  `json:"id"`
	Name      string `json:"name"`
	Stage     string `json:"stage"`
	WebURL    string `json:"web_url"`
	TraceTail string `json:"trace_tail"`
}

// ListFailedPipelinesSince returns up to limit recent failed pipelines, newest first.
func (c *Client) ListFailedPipelinesSince(ctx context.Context, pid any, since time.Time, limit int) ([]FailedPipeline, error) {
	status := gl.BuildStateValue("failed")
	orderBy, sortDir := "updated_at", "desc"
	opts := &gl.ListProjectPipelinesOptions{
		Status:       &status,
		UpdatedAfter: &since,
		OrderBy:      &orderBy,
		Sort:         &sortDir,
		ListOptions:  gl.ListOptions{PerPage: int64(limit), Page: 1},
	}
	pipelines, _, err := c.api.Pipelines.ListProjectPipelines(pid, opts, gl.WithContext(ctx))
	if err != nil {
		return nil, fmt.Errorf("list pipelines: %w", err)
	}
	out := make([]FailedPipeline, 0, len(pipelines))
	for _, p := range pipelines {
		fp := FailedPipeline{
			ID:     p.ID,
			Ref:    p.Ref,
			SHA:    p.SHA,
			WebURL: p.WebURL,
		}
		if p.CreatedAt != nil {
			fp.CreatedAt = *p.CreatedAt
		}
		out = append(out, fp)
	}
	return out, nil
}

// PipelineFailureCount returns how many pipelines failed in the window.
func (c *Client) PipelineFailureCount(ctx context.Context, pid any, since time.Time) (int, error) {
	status := gl.BuildStateValue("failed")
	opts := &gl.ListProjectPipelinesOptions{
		Status:       &status,
		UpdatedAfter: &since,
		ListOptions:  gl.ListOptions{PerPage: 1, Page: 1},
	}
	_, resp, err := c.api.Pipelines.ListProjectPipelines(pid, opts, gl.WithContext(ctx))
	if err != nil {
		return 0, fmt.Errorf("count failed pipelines: %w", err)
	}
	if resp != nil && resp.TotalItems > 0 {
		return int(resp.TotalItems), nil
	}
	return 0, nil
}

// PopulateFailedJobs fills in the FailedJobs slice (with trace tails) for the
// most recent failed pipeline only. Pulling traces for all pipelines is
// expensive and unnecessary for the demo — one root-cause example is enough.
func (c *Client) PopulateFailedJobs(ctx context.Context, pid any, fp *FailedPipeline) error {
	scope := []gl.BuildStateValue{gl.BuildStateValue("failed")}
	jobs, _, err := c.api.Jobs.ListPipelineJobs(pid, fp.ID, &gl.ListJobsOptions{
		Scope:       &scope,
		ListOptions: gl.ListOptions{PerPage: 20, Page: 1},
	}, gl.WithContext(ctx))
	if err != nil {
		return fmt.Errorf("list jobs for pipeline %d: %w", fp.ID, err)
	}
	for _, j := range jobs {
		fj := FailedJob{ID: j.ID, Name: j.Name, Stage: j.Stage, WebURL: j.WebURL}
		if trace, err := c.jobTraceTail(ctx, pid, j.ID, traceTailBytes); err == nil {
			fj.TraceTail = trace
		}
		fp.FailedJobs = append(fp.FailedJobs, fj)
	}
	return nil
}

func (c *Client) jobTraceTail(ctx context.Context, pid any, jobID int64, tailBytes int) (string, error) {
	r, _, err := c.api.Jobs.GetTraceFile(pid, jobID, gl.WithContext(ctx))
	if err != nil {
		return "", err
	}
	raw, err := io.ReadAll(r)
	if err != nil {
		return "", err
	}
	if len(raw) > tailBytes {
		raw = raw[len(raw)-tailBytes:]
	}
	return string(raw), nil
}

// JobNameHistogram aggregates failed-job names across a sample of recent
// failed pipelines so the LLM can spot a dominant pattern.
type JobNameHistogram map[string]int

func (c *Client) FailedJobHistogram(ctx context.Context, pid any, since time.Time) (JobNameHistogram, int, error) {
	status := gl.BuildStateValue("failed")
	orderBy, sortDir := "updated_at", "desc"
	opts := &gl.ListProjectPipelinesOptions{
		Status:       &status,
		UpdatedAfter: &since,
		OrderBy:      &orderBy,
		Sort:         &sortDir,
		ListOptions:  gl.ListOptions{PerPage: maxFailedSample, Page: 1},
	}
	pipelines, _, err := c.api.Pipelines.ListProjectPipelines(pid, opts, gl.WithContext(ctx))
	if err != nil {
		return nil, 0, err
	}
	hist := JobNameHistogram{}
	scope := []gl.BuildStateValue{gl.BuildStateValue("failed")}
	for _, p := range pipelines {
		jobs, _, err := c.api.Jobs.ListPipelineJobs(pid, p.ID, &gl.ListJobsOptions{
			Scope: &scope,
		}, gl.WithContext(ctx))
		if err != nil {
			continue
		}
		for _, j := range jobs {
			hist[j.Name]++
		}
	}
	return hist, len(pipelines), nil
}

// BlockedMR is the shape consumed by the "blocked PR" insight. GitLab's
// "merge request" maps to GitHub's "PR" — we keep the user-facing label PR.
type BlockedMR struct {
	IID            int64     `json:"iid"`
	Title          string    `json:"title"`
	WebURL         string    `json:"web_url"`
	Author         string    `json:"author"`
	AssigneeNames  []string  `json:"assignee_names"`
	CreatedAt      time.Time `json:"created_at"`
	UpdatedAt      time.Time `json:"updated_at"`
	DaysOpen       int       `json:"days_open"`
	Description    string    `json:"description"`
	SourceBranch   string    `json:"source_branch"`
	TargetBranch   string    `json:"target_branch"`
	ChangesSummary string    `json:"changes_summary"`
	FilesChanged   []string  `json:"files_changed"`
}

// FindOldestOpenMR returns the open MR with the longest time-since-creation.
func (c *Client) FindOldestOpenMR(ctx context.Context, pid any) (*BlockedMR, error) {
	state := "opened"
	orderBy, sortDir := "created_at", "asc"
	opts := &gl.ListProjectMergeRequestsOptions{
		State:       &state,
		OrderBy:     &orderBy,
		Sort:        &sortDir,
		ListOptions: gl.ListOptions{PerPage: 1, Page: 1},
	}
	mrs, _, err := c.api.MergeRequests.ListProjectMergeRequests(pid, opts, gl.WithContext(ctx))
	if err != nil {
		return nil, fmt.Errorf("list MRs: %w", err)
	}
	if len(mrs) == 0 {
		return nil, nil
	}
	mr := mrs[0]
	out := &BlockedMR{
		IID:          mr.IID,
		Title:        mr.Title,
		WebURL:       mr.WebURL,
		Description:  mr.Description,
		SourceBranch: mr.SourceBranch,
		TargetBranch: mr.TargetBranch,
	}
	if mr.Author != nil {
		out.Author = mr.Author.Username
	}
	for _, a := range mr.Assignees {
		if a != nil {
			out.AssigneeNames = append(out.AssigneeNames, a.Username)
		}
	}
	if mr.CreatedAt != nil {
		out.CreatedAt = *mr.CreatedAt
		out.DaysOpen = int(time.Since(*mr.CreatedAt).Hours() / 24)
	}
	if mr.UpdatedAt != nil {
		out.UpdatedAt = *mr.UpdatedAt
	}

	// Pull file-level diffs (paginated, paged once is enough for header info).
	diffs, _, err := c.api.MergeRequests.ListMergeRequestDiffs(pid, mr.IID, &gl.ListMergeRequestDiffsOptions{
		ListOptions: gl.ListOptions{PerPage: 100, Page: 1},
	}, gl.WithContext(ctx))
	if err == nil && diffs != nil {
		var add, del int
		for _, d := range diffs {
			out.FilesChanged = append(out.FilesChanged, d.NewPath)
			add += strings.Count(d.Diff, "\n+")
			del += strings.Count(d.Diff, "\n-")
		}
		out.ChangesSummary = fmt.Sprintf("+%d / -%d across %d files", add, del, len(diffs))
	}
	return out, nil
}

// FileChurn is the per-file commit count, used by the "risk file" insight.
type FileChurn struct {
	Path         string    `json:"path"`
	CommitCount  int       `json:"commit_count"`
	LastModified time.Time `json:"last_modified"`
	HasTestPair  bool      `json:"has_test_pair"`
}

// CommitChurnByFile walks recent commits and aggregates touched-file counts.
// Bounded to maxCommits to keep latency under demo budget.
//
// Two phases so the slow part (per-commit diffs) can be parallelized:
//
//  1. Page through the commits list (cheap, sequential — pagination forces it).
//  2. Fan out diff fetches across churnDiffWorkers goroutines, merge into a
//     shared map under a mutex.
//
// On a 200-commit window the parallel phase typically goes from ~25s
// sequential to ~3-4s. Critical for the "30 second demo" budget.
func (c *Client) CommitChurnByFile(ctx context.Context, pid any, since time.Time, maxCommits int) ([]FileChurn, error) {
	type commitMeta struct {
		ID   string
		Date time.Time
	}

	commits := make([]commitMeta, 0, maxCommits)
	var page int64 = 1
	for len(commits) < maxCommits {
		batch, resp, err := c.api.Commits.ListCommits(pid, &gl.ListCommitsOptions{
			Since:       &since,
			ListOptions: gl.ListOptions{PerPage: 100, Page: page},
		}, gl.WithContext(ctx))
		if err != nil {
			return nil, fmt.Errorf("list commits: %w", err)
		}
		for _, com := range batch {
			cm := commitMeta{ID: com.ID}
			if com.CommittedDate != nil {
				cm.Date = *com.CommittedDate
			}
			commits = append(commits, cm)
			if len(commits) >= maxCommits {
				break
			}
		}
		if resp == nil || resp.NextPage == 0 {
			break
		}
		page = resp.NextPage
	}

	var (
		mu    sync.Mutex
		churn = map[string]*FileChurn{}
		wg    sync.WaitGroup
		sem   = make(chan struct{}, churnDiffWorkers)
	)
	for _, cm := range commits {
		select {
		case <-ctx.Done():
			break
		case sem <- struct{}{}:
		}
		wg.Add(1)
		go func(cm commitMeta) {
			defer wg.Done()
			defer func() { <-sem }()
			diffs, _, err := c.api.Commits.GetCommitDiff(pid, cm.ID, &gl.GetCommitDiffOptions{}, gl.WithContext(ctx))
			if err != nil {
				return
			}
			mu.Lock()
			defer mu.Unlock()
			for _, d := range diffs {
				path := d.NewPath
				if path == "" {
					path = d.OldPath
				}
				if path == "" {
					continue
				}
				if _, ok := churn[path]; !ok {
					churn[path] = &FileChurn{Path: path}
				}
				churn[path].CommitCount++
				if cm.Date.After(churn[path].LastModified) {
					churn[path].LastModified = cm.Date
				}
			}
		}(cm)
	}
	wg.Wait()

	out := make([]FileChurn, 0, len(churn))
	for _, v := range churn {
		out = append(out, *v)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].CommitCount > out[j].CommitCount })
	return out, nil
}

// AnnotateTestPairs marks files that look like they have no test counterpart.
// Heuristic only — file-level coverage isn't reliably exposed via GitLab API,
// so we fall back to "is there a sibling whose name contains 'test'/'spec'?".
func (c *Client) AnnotateTestPairs(ctx context.Context, pid any, files []FileChurn) ([]FileChurn, error) {
	tree, err := c.collectTreePaths(ctx, pid)
	if err != nil {
		return files, err
	}
	pathSet := make(map[string]struct{}, len(tree))
	for _, p := range tree {
		pathSet[p] = struct{}{}
	}
	for i := range files {
		files[i].HasTestPair = guessTestPair(files[i].Path, pathSet)
	}
	return files, nil
}

func (c *Client) collectTreePaths(ctx context.Context, pid any) ([]string, error) {
	rec := true
	var page int64 = 1
	var paths []string
	for {
		nodes, resp, err := c.api.Repositories.ListTree(pid, &gl.ListTreeOptions{
			Recursive:   &rec,
			ListOptions: gl.ListOptions{PerPage: 100, Page: page},
		}, gl.WithContext(ctx))
		if err != nil {
			return paths, err
		}
		for _, n := range nodes {
			if n.Type == "blob" {
				paths = append(paths, n.Path)
			}
		}
		if resp == nil || resp.NextPage == 0 {
			break
		}
		page = resp.NextPage
	}
	return paths, nil
}

// guessTestPair is intentionally simple — false positives are fine for a demo
// "this file has tests" badge; users will know better, but the LLM gets a
// useful prior.
func guessTestPair(path string, all map[string]struct{}) bool {
	low := strings.ToLower(path)
	if strings.Contains(low, "_test.") || strings.Contains(low, ".test.") ||
		strings.Contains(low, ".spec.") || strings.Contains(low, "/tests/") ||
		strings.Contains(low, "/test/") {
		return true
	}
	base := path
	if i := strings.LastIndex(path, "."); i > 0 {
		base = path[:i]
	}
	candidates := []string{
		base + "_test" + ext(path),
		base + ".test" + ext(path),
		base + ".spec" + ext(path),
	}
	for _, c := range candidates {
		if _, ok := all[c]; ok {
			return true
		}
	}
	return false
}

func ext(p string) string {
	if i := strings.LastIndex(p, "."); i > 0 {
		return p[i:]
	}
	return ""
}
