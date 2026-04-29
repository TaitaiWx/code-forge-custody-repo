// Package insights orchestrates the three demo cards from claude.md §5:
// CI failure diagnosis, blocked-PR breakdown, and risk-file alert.
//
// Each function pulls data from GitLab, then asks the AI service to interpret.
// They're written to fail soft: if any single card errors out, the others
// still render — the demo's promise is "30 seconds, three cards", not
// "all-or-nothing".
package insights

import (
	"context"
	"fmt"
	"sort"
	"time"

	"github.com/fengwenxuan/code-forge-demo/code-custody/backend/internal/ai"
	"github.com/fengwenxuan/code-forge-demo/code-custody/backend/internal/gitlab"
)

type Deps struct {
	GL          *gitlab.Client
	AI          *ai.Client
	Lookback    time.Duration
	ProjectID   any
	ProjectPath string
}

// CIFailureCard is the JSON the frontend renders for card #1.
type CIFailureCard struct {
	Status        string                  `json:"status"`
	Error         string                  `json:"error,omitempty"`
	TotalFailures int                     `json:"total_failures"`
	LookbackDays  int                     `json:"lookback_days"`
	Latest        *gitlab.FailedPipeline  `json:"latest,omitempty"`
	JobHistogram  []KeyVal                `json:"job_histogram,omitempty"`
	AI            *ai.CIFailureResponse   `json:"ai,omitempty"`
}

type KeyVal struct {
	Key   string `json:"key"`
	Value int    `json:"value"`
}

func RunCIFailureCard(ctx context.Context, d Deps) CIFailureCard {
	card := CIFailureCard{Status: "ok", LookbackDays: int(d.Lookback.Hours() / 24)}
	since := time.Now().Add(-d.Lookback)

	total, err := d.GL.PipelineFailureCount(ctx, d.ProjectID, since)
	if err != nil {
		return failCI(card, fmt.Errorf("count failures: %w", err))
	}
	card.TotalFailures = total
	if total == 0 {
		card.Status = "empty"
		return card
	}

	hist, _, err := d.GL.FailedJobHistogram(ctx, d.ProjectID, since)
	if err != nil {
		return failCI(card, err)
	}
	card.JobHistogram = sortHist(hist)

	pipelines, err := d.GL.ListFailedPipelinesSince(ctx, d.ProjectID, since, 1)
	if err != nil || len(pipelines) == 0 {
		return failCI(card, fmt.Errorf("fetch latest failure: %w", err))
	}
	latest := pipelines[0]
	if err := d.GL.PopulateFailedJobs(ctx, d.ProjectID, &latest); err != nil {
		return failCI(card, err)
	}
	card.Latest = &latest

	var lf ai.LatestFailureCtx
	lf.PipelineID = latest.ID
	lf.Ref = latest.Ref
	lf.SHA = latest.SHA
	lf.WebURL = latest.WebURL
	if len(latest.FailedJobs) > 0 {
		lf.JobName = latest.FailedJobs[0].Name
		lf.JobStage = latest.FailedJobs[0].Stage
		lf.TraceTail = latest.FailedJobs[0].TraceTail
	}

	resp, err := d.AI.DiagnoseCIFailure(ctx, ai.CIFailureRequest{
		LookbackDays:  card.LookbackDays,
		TotalFailures: total,
		JobNameCounts: hist,
		LatestFailure: lf,
		ProjectPath:   d.ProjectPath,
	})
	if err != nil {
		return failCI(card, err)
	}
	card.AI = resp
	return card
}

func failCI(c CIFailureCard, err error) CIFailureCard {
	c.Status = "error"
	c.Error = err.Error()
	return c
}

// BlockedPRCard is the JSON the frontend renders for card #2.
type BlockedPRCard struct {
	Status string                 `json:"status"`
	Error  string                 `json:"error,omitempty"`
	MR     *gitlab.BlockedMR      `json:"mr,omitempty"`
	AI     *ai.BlockedPRResponse  `json:"ai,omitempty"`
}

func RunBlockedPRCard(ctx context.Context, d Deps) BlockedPRCard {
	card := BlockedPRCard{Status: "ok"}
	mr, err := d.GL.FindOldestOpenMR(ctx, d.ProjectID)
	if err != nil {
		return failPR(card, err)
	}
	if mr == nil {
		card.Status = "empty"
		return card
	}
	card.MR = mr
	resp, err := d.AI.ReviewBlockedPR(ctx, ai.BlockedPRRequest{
		IID:            mr.IID,
		Title:          mr.Title,
		Author:         mr.Author,
		Assignees:      mr.AssigneeNames,
		DaysOpen:       mr.DaysOpen,
		Description:    mr.Description,
		ChangesSummary: mr.ChangesSummary,
		FilesChanged:   mr.FilesChanged,
		WebURL:         mr.WebURL,
		ProjectPath:    d.ProjectPath,
	})
	if err != nil {
		return failPR(card, err)
	}
	card.AI = resp
	return card
}

func failPR(c BlockedPRCard, err error) BlockedPRCard {
	c.Status = "error"
	c.Error = err.Error()
	return c
}

// RiskFilesCard is the JSON the frontend renders for card #3.
type RiskFilesCard struct {
	Status       string             `json:"status"`
	Error        string             `json:"error,omitempty"`
	LookbackDays int                `json:"lookback_days"`
	TopFiles     []gitlab.FileChurn `json:"top_files,omitempty"`
	AI           *ai.RiskFilesResponse `json:"ai,omitempty"`
}

const (
	maxCommitsScanned = 200
	topFilesForAI     = 8
)

func RunRiskFilesCard(ctx context.Context, d Deps) RiskFilesCard {
	card := RiskFilesCard{Status: "ok", LookbackDays: int(d.Lookback.Hours() / 24)}
	since := time.Now().Add(-d.Lookback)

	churn, err := d.GL.CommitChurnByFile(ctx, d.ProjectID, since, maxCommitsScanned)
	if err != nil {
		return failRF(card, err)
	}
	if len(churn) == 0 {
		card.Status = "empty"
		return card
	}

	top := churn
	if len(top) > topFilesForAI {
		top = top[:topFilesForAI]
	}
	top, err = d.GL.AnnotateTestPairs(ctx, d.ProjectID, top)
	if err != nil {
		// Annotation is best-effort; continue with what we have.
		_ = err
	}
	card.TopFiles = top

	items := make([]ai.RiskFileItem, 0, len(top))
	for _, f := range top {
		items = append(items, ai.RiskFileItem{
			Path:         f.Path,
			CommitCount:  f.CommitCount,
			HasTestPair:  f.HasTestPair,
			LastModified: f.LastModified,
		})
	}
	resp, err := d.AI.AssessRiskFiles(ctx, ai.RiskFilesRequest{
		LookbackDays: card.LookbackDays,
		ProjectPath:  d.ProjectPath,
		Files:        items,
	})
	if err != nil {
		return failRF(card, err)
	}
	card.AI = resp
	return card
}

func failRF(c RiskFilesCard, err error) RiskFilesCard {
	c.Status = "error"
	c.Error = err.Error()
	return c
}

func sortHist(h map[string]int) []KeyVal {
	out := make([]KeyVal, 0, len(h))
	for k, v := range h {
		out = append(out, KeyVal{Key: k, Value: v})
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Value > out[j].Value })
	return out
}
