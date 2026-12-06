package ci

import (
	"context"
	"errors"
	"fmt"
	"io/fs"
	"strings"

	"github.com/fengwenxuan/forged/internal/store"
)

const MergeQueueTrigger = "merge_queue"
const MergeQueueRunnerHeader = "X-Forge-Merge-Queue"

var ErrMergeQueueWorkflow = errors.New("invalid merge queue workflow")

// ParseMergeQueueWorkflow accepts an explicitly configured validation workflow
// from the target commit. Candidate code is executed without repository secrets.
func ParseMergeQueueWorkflow(path string, data []byte) (*Workflow, error) {
	if !fs.ValidPath(path) || !(strings.HasSuffix(path, ".yaml") || strings.HasSuffix(path, ".yml")) {
		return nil, ErrMergeQueueWorkflow
	}
	if len(data) > 1<<20 {
		return nil, fmt.Errorf("%w: YAML exceeds 1 MiB", ErrMergeQueueWorkflow)
	}
	workflow, err := ParseWorkflow(data)
	if err != nil {
		return nil, fmt.Errorf("%w: %w", ErrMergeQueueWorkflow, err)
	}
	for name, job := range workflow.Jobs {
		if job.Environment != nil || job.When == "manual" {
			return nil, fmt.Errorf("%w: job %s must be automatic and have no deployment environment", ErrMergeQueueWorkflow, name)
		}
		for _, service := range job.Services {
			if len(service.Ports) != 0 || strings.TrimSpace(service.Options) != "" {
				return nil, fmt.Errorf("%w: job %s uses service options or ports requiring Rust validation", ErrMergeQueueWorkflow, name)
			}
		}
		for _, step := range job.Steps {
			if step.Uses != "" && !IsWorkflowCache(step.Uses) {
				if _, ok := TranslateUses(step.Uses, step.With); !ok {
					return nil, fmt.Errorf("%w: job %s uses an unsupported action", ErrMergeQueueWorkflow, name)
				}
			}
		}
	}
	return workflow, nil
}

func (e *Engine) TriggerMergeQueue(ctx context.Context, repo *store.Repo, entry *store.MergeQueueEntry, wf *Workflow) error {
	_, err := e.queueWorkflow(ctx, store.Pipeline{
		RepoID: repo.ID, Ref: "refs/heads/" + entry.TargetBranch, CommitSHA: entry.CandidateSHA, Workflow: entry.Workflow,
		WorkflowSHA: entry.BaseSHA, Trigger: MergeQueueTrigger, MergeQueueEntryID: entry.ID,
	}, wf, nil)
	return err
}
