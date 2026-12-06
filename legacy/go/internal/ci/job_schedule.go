package ci

import (
	"context"
	"fmt"
	"strings"
	"sync"

	"github.com/fengwenxuan/forged/internal/store"
)

type jobResult struct {
	job    *store.Job
	status string
	err    error
}

func (e *Engine) scheduleJobs(ctx context.Context, work string, repo *store.Repo, pipeline *store.Pipeline, workflow *Workflow, jobs []*store.Job) (string, error) {
	ctx, cancel := context.WithCancel(ctx)
	var running sync.WaitGroup
	defer func() {
		cancel()
		running.Wait()
	}()

	// A job depending on a matrix base must wait for every matrix instance.
	// A parked job is still unfinished and must keep its dependents pending.
	unfinished := make(map[string]int)
	failedBase := make(map[string]bool)
	started := make(map[int64]bool)
	remaining := len(jobs)
	for _, job := range jobs {
		base := baseName(job.Name)
		switch job.Status {
		case "success", "failure", "canceled":
			remaining--
			started[job.ID] = true
			failedBase[base] = failedBase[base] || job.Status != "success"
		default:
			unfinished[base]++
		}
	}
	finish := func(job *store.Job, status string) {
		base := baseName(job.Name)
		unfinished[base]--
		remaining--
		failedBase[base] = failedBase[base] || status != "success"
	}

	var envMu sync.Mutex // Jobs in this run share an approval per environment.
	results := make(chan jobResult, len(jobs))
	inFlight := 0
	parked := false
	for remaining > 0 {
		if err := ctx.Err(); err != nil {
			return "", err
		}
		progress := false
		for _, job := range jobs {
			if started[job.ID] {
				continue
			}
			ready, blocked := dependencyStatus(job.Needs, unfinished, failedBase)
			if !ready {
				continue
			}
			started[job.ID] = true
			progress = true
			if blocked {
				if err := e.st.UpdateJobStatus(ctx, job.ID, "canceled", 0); err != nil {
					return "", err
				}
				e.appendLog(ctx, job.ID, "system", fmt.Sprintf("==> Skipped: dep %v not satisfied", job.Needs))
				e.closeSubs(job.ID)
				finish(job, "canceled")
				continue
			}
			spec, ok := workflow.Jobs[baseName(job.Name)]
			if !ok {
				return "", fmt.Errorf("job %q missing from workflow", job.Name)
			}
			inFlight++
			running.Go(func() {
				status, err := e.executeScheduledJob(ctx, work, repo, pipeline, job, spec, workflow.Env, &envMu)
				results <- jobResult{job: job, status: status, err: err}
			})
		}
		if inFlight == 0 {
			if progress {
				continue
			}
			if parked {
				return "awaiting_approval", nil
			}
			return "", fmt.Errorf("workflow contains cyclic job dependencies")
		}
		select {
		case <-ctx.Done():
			return "", ctx.Err()
		case result := <-results:
			inFlight--
			if result.err != nil {
				return "", result.err
			}
			if result.status == "awaiting_approval" {
				parked = true
			} else {
				finish(result.job, result.status)
			}
		}
	}
	for _, failed := range failedBase {
		if failed {
			return "failure", nil
		}
	}
	return "success", nil
}

func dependencyStatus(needs string, unfinished map[string]int, failedBase map[string]bool) (ready, failed bool) {
	for _, dep := range splitCSV(needs) {
		if unfinished[dep] > 0 {
			return false, false
		}
		failed = failed || failedBase[dep]
	}
	return true, failed
}

func (e *Engine) executeScheduledJob(ctx context.Context, work string, repo *store.Repo, pipeline *store.Pipeline,
	job *store.Job, spec Job, workflowEnv map[string]string, envMu *sync.Mutex) (string, error) {
	switch job.Status {
	case "queued-external", "queued-local", "queued-shell", "running", "manual_pending":
		return "awaiting_approval", nil
	}
	if spec.IsManual() && !job.ManualTriggered {
		if err := e.st.SetJobStatus(ctx, job.ID, "manual_pending"); err != nil {
			return "", err
		}
		e.appendLog(ctx, job.ID, "system", "==> Job parked: waiting for manual trigger")
		return "awaiting_approval", nil
	}

	var deploymentID int64
	if envName := spec.EnvironmentName(); envName != "" {
		envMu.Lock()
		id, state, err := e.prepareEnvironment(ctx, repo.ID, pipeline, envName)
		envMu.Unlock()
		if err != nil {
			return "", err
		}
		deploymentID = id
		switch state {
		case "pending":
			e.appendLog(ctx, job.ID, "system", fmt.Sprintf("==> environment: %s (deployment #%d) waiting for approval", envName, id))
			return "awaiting_approval", e.st.SetJobStatus(ctx, job.ID, "awaiting_approval")
		case "rejected":
			e.appendLog(ctx, job.ID, "system", fmt.Sprintf("==> environment: %s rejected", envName))
			return "failure", e.st.UpdateJobStatus(ctx, job.ID, "failure", 1)
		}
	}

	if e.requireExternal || spec.IsSelfHosted() {
		if err := e.st.QueueJobForExternalRunner(ctx, job.ID, deploymentID); err != nil {
			return "", fmt.Errorf("queue job %q for external runner: %w", job.Name, err)
		}
		e.appendLog(ctx, job.ID, "system", fmt.Sprintf("==> Queued for external runner (labels: %s)", strings.Join(spec.Labels(), ", ")))
		return "awaiting_approval", nil
	}
	combo := comboFromKey(job.MatrixKey)
	env := mergeEnv(nil, workflowEnv, combo.Vars)
	env = mergeEnv(env, spec.Env, combo.Vars)
	return e.runJob(ctx, work, repo, pipeline, job, spec, combo, env, deploymentID)
}

func (e *Engine) prepareEnvironment(ctx context.Context, repoID int64, pipeline *store.Pipeline, name string) (int64, string, error) {
	env, err := e.st.GetEnvironment(ctx, repoID, name)
	if err != nil {
		return 0, "", fmt.Errorf("load environment %q: %w", name, err)
	}
	branch := strings.TrimPrefix(pipeline.Ref, "refs/heads/")
	if !env.AllowsBranch(branch) {
		return 0, "", fmt.Errorf("branch %q is not allowed for environment %q", branch, name)
	}
	existing, err := e.findExistingDeployment(ctx, pipeline.ID, env.ID)
	if err != nil {
		return 0, "", err
	}
	if existing != nil {
		if env.RequireApproval && existing.State != "pending" && existing.State != "rejected" && existing.ApprovedBy == 0 {
			return 0, "", fmt.Errorf("environment %q requires a recorded approval", name)
		}
		return existing.ID, existing.State, nil
	}
	state := "in_progress"
	if env.RequireApproval {
		state = "pending"
	}
	deployment, err := e.st.CreateDeployment(ctx, store.Deployment{
		RepoID:          repoID,
		EnvironmentID:   env.ID,
		EnvironmentName: name,
		CommitSHA:       pipeline.CommitSHA,
		Branch:          branch,
		PipelineID:      pipeline.ID,
		State:           state,
		TriggeredByName: "ci",
		Description:     fmt.Sprintf("CI deployment of %.8s", pipeline.CommitSHA),
	})
	if err != nil {
		return 0, "", err
	}
	return deployment.ID, deployment.State, nil
}
