// Package ai is the Go-side HTTP client for the standalone Python AI service.
// Per claude.md §6.2 the AI service runs as a separate process — this package
// must not import anything LLM-specific, only marshal JSON over HTTP.
package ai

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"time"
)

type Client struct {
	baseURL string
	http    *http.Client
}

func NewClient(baseURL string) *Client {
	return &Client{
		baseURL: baseURL,
		http:    &http.Client{Timeout: 90 * time.Second},
	}
}

// --- request / response shapes ---------------------------------------------

type CIFailureRequest struct {
	LookbackDays    int               `json:"lookback_days"`
	TotalFailures   int               `json:"total_failures"`
	JobNameCounts   map[string]int    `json:"job_name_counts"`
	LatestFailure   LatestFailureCtx  `json:"latest_failure"`
	ProjectPath     string            `json:"project_path"`
}

type LatestFailureCtx struct {
	PipelineID int64  `json:"pipeline_id"`
	Ref        string `json:"ref"`
	SHA        string `json:"sha"`
	JobName    string `json:"job_name"`
	JobStage   string `json:"job_stage"`
	TraceTail  string `json:"trace_tail"`
	WebURL     string `json:"web_url"`
}

type CIFailureResponse struct {
	Headline       string     `json:"headline"`
	RootCause      string     `json:"root_cause"`
	DominantSignal string     `json:"dominant_signal"`
	FixPRDraft     PRDraftDoc `json:"fix_pr_draft"`
}

type PRDraftDoc struct {
	Title       string `json:"title"`
	Branch      string `json:"branch"`
	Description string `json:"description"`
	Diff        string `json:"diff"`
}

type BlockedPRRequest struct {
	IID            int64    `json:"iid"`
	Title          string   `json:"title"`
	Author         string   `json:"author"`
	Assignees      []string `json:"assignees"`
	DaysOpen       int      `json:"days_open"`
	Description    string   `json:"description"`
	ChangesSummary string   `json:"changes_summary"`
	FilesChanged   []string `json:"files_changed"`
	WebURL         string   `json:"web_url"`
	ProjectPath    string   `json:"project_path"`
}

type BlockedPRResponse struct {
	Headline       string `json:"headline"`
	ReviewComment  string `json:"review_comment"`
	DingTalkDraft  string `json:"dingtalk_draft"`
	NextActionHint string `json:"next_action_hint"`
}

type RiskFilesRequest struct {
	LookbackDays int            `json:"lookback_days"`
	ProjectPath  string         `json:"project_path"`
	Files        []RiskFileItem `json:"files"`
}

type RiskFileItem struct {
	Path         string    `json:"path"`
	CommitCount  int       `json:"commit_count"`
	HasTestPair  bool      `json:"has_test_pair"`
	LastModified time.Time `json:"last_modified"`
}

type RiskFilesResponse struct {
	Headline string             `json:"headline"`
	Picks    []RiskFileVerdict  `json:"picks"`
}

type RiskFileVerdict struct {
	Path                string `json:"path"`
	WhyRisky            string `json:"why_risky"`
	RefactorSuggestion  string `json:"refactor_suggestion"`
}

// --- transport --------------------------------------------------------------

func (c *Client) DiagnoseCIFailure(ctx context.Context, in CIFailureRequest) (*CIFailureResponse, error) {
	out := &CIFailureResponse{}
	return out, c.post(ctx, "/v1/ci-failure", in, out)
}

func (c *Client) ReviewBlockedPR(ctx context.Context, in BlockedPRRequest) (*BlockedPRResponse, error) {
	out := &BlockedPRResponse{}
	return out, c.post(ctx, "/v1/blocked-pr", in, out)
}

func (c *Client) AssessRiskFiles(ctx context.Context, in RiskFilesRequest) (*RiskFilesResponse, error) {
	out := &RiskFilesResponse{}
	return out, c.post(ctx, "/v1/risk-files", in, out)
}

func (c *Client) post(ctx context.Context, path string, in, out any) error {
	body, err := json.Marshal(in)
	if err != nil {
		return fmt.Errorf("marshal %s: %w", path, err)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, c.baseURL+path, bytes.NewReader(body))
	if err != nil {
		return err
	}
	req.Header.Set("Content-Type", "application/json")
	resp, err := c.http.Do(req)
	if err != nil {
		return fmt.Errorf("ai service %s: %w", path, err)
	}
	defer resp.Body.Close()
	raw, _ := io.ReadAll(resp.Body)
	if resp.StatusCode >= 400 {
		return fmt.Errorf("ai service %s status %d: %s", path, resp.StatusCode, string(raw))
	}
	if err := json.Unmarshal(raw, out); err != nil {
		return fmt.Errorf("decode %s: %w (body=%s)", path, err, string(raw))
	}
	return nil
}
