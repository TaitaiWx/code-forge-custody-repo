// Package ai is the Go-side HTTP client for the standalone Python AI service.
// Per claude.md §6.2 the AI service runs as a separate process — this package
// must not import anything LLM-specific, only marshal JSON over HTTP.
package ai

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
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

// HTTPError is returned when the AI service responds with a non-2xx status.
// It's a typed error so retry logic can inspect the status code.
type HTTPError struct {
	Status int
	Body   string
	Path   string
}

func (e *HTTPError) Error() string {
	return fmt.Sprintf("ai service %s status %d: %s", e.Path, e.Status, e.Body)
}

// --- request / response shapes ---------------------------------------------

type CIFailureRequest struct {
	LookbackDays  int              `json:"lookback_days"`
	TotalFailures int              `json:"total_failures"`
	JobNameCounts map[string]int   `json:"job_name_counts"`
	LatestFailure LatestFailureCtx `json:"latest_failure"`
	ProjectPath   string           `json:"project_path"`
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
	Headline string            `json:"headline"`
	Picks    []RiskFileVerdict `json:"picks"`
}

type RiskFileVerdict struct {
	Path               string `json:"path"`
	WhyRisky           string `json:"why_risky"`
	RefactorSuggestion string `json:"refactor_suggestion"`
}

// HealthInfo mirrors the AI service's GET /health response.
type HealthInfo struct {
	Status        string `json:"status"`
	Model         string `json:"model"`
	BaseURL       string `json:"base_url"`
	KeyConfigured bool   `json:"key_configured"`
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

// Health pings the AI service. No retry — /api/health is allowed to report
// "degraded" cleanly without burning extra round-trips.
func (c *Client) Health(ctx context.Context) (*HealthInfo, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, c.baseURL+"/health", nil)
	if err != nil {
		return nil, err
	}
	resp, err := c.http.Do(req)
	if err != nil {
		return nil, fmt.Errorf("ai service /health: %w", err)
	}
	defer resp.Body.Close()
	raw, _ := io.ReadAll(resp.Body)
	if resp.StatusCode >= 400 {
		return nil, &HTTPError{Status: resp.StatusCode, Body: string(raw), Path: "/health"}
	}
	var hi HealthInfo
	if err := json.Unmarshal(raw, &hi); err != nil {
		return nil, fmt.Errorf("decode /health: %w", err)
	}
	return &hi, nil
}

// post sends a request and retries once on transient failure (network error
// or 5xx). LLM endpoints are slow; one well-timed retry is the right
// reliability/latency tradeoff for a demo. Don't retry 4xx — those are bugs.
func (c *Client) post(ctx context.Context, path string, in, out any) error {
	const maxAttempts = 2
	const backoff = 1 * time.Second

	var lastErr error
	for attempt := 0; attempt < maxAttempts; attempt++ {
		if attempt > 0 {
			select {
			case <-ctx.Done():
				return ctx.Err()
			case <-time.After(backoff):
			}
		}
		err := c.postOnce(ctx, path, in, out)
		if err == nil {
			return nil
		}
		if !isTransient(err) {
			return err
		}
		lastErr = err
	}
	return fmt.Errorf("ai service %s: gave up after %d attempts: %w", path, maxAttempts, lastErr)
}

func (c *Client) postOnce(ctx context.Context, path string, in, out any) error {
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
		return &HTTPError{Status: resp.StatusCode, Body: string(raw), Path: path}
	}
	if err := json.Unmarshal(raw, out); err != nil {
		return fmt.Errorf("decode %s: %w (body=%s)", path, err, string(raw))
	}
	return nil
}

// isTransient says whether an error is worth retrying. We retry network /
// timeout errors and 502/503/504 (gateway-side flakes). 500 is more often a
// code bug than a transient hiccup, so we don't retry it.
func isTransient(err error) bool {
	if err == nil {
		return false
	}
	var herr *HTTPError
	if errors.As(err, &herr) {
		return herr.Status == 502 || herr.Status == 503 || herr.Status == 504
	}
	return true
}
