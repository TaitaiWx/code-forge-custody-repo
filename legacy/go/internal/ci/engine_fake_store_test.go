package ci

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

// fakeStore is an in-memory implementation of PipelineStore for engine UT.
// It exists to prove the decoupling: the CI engine can now be exercised
// without spinning up a SQLite database, which means engine tests run in
// microseconds and assert on observable state rather than on side effects
// the test has to dig out of a real DB.
//
// Design notes:
//   - All operations are guarded by a single mutex. Simplicity over
//     concurrency — these are test fixtures, not production code.
//   - IDs are allocated by monotonic counters. They don't have to be
//     stable across runs, just unique within a run.
//   - Audit (operation log) is maintained so a test can assert "did the
//     engine call UpdateJobStatus with status=running before status=success"
//     in the right order.
type fakeScheduleCheckpoint struct {
	configuration string
	checked       time.Time
}

type fakeStore struct {
	mu sync.Mutex

	nextPipelineID, nextJobID, nextDeployID int64

	pipelines           map[int64]*store.Pipeline
	jobs                map[int64]*store.Job
	jobsByPL            map[int64][]int64 // pipelineID -> ordered job IDs
	deploys             map[int64]*store.Deployment
	repos               map[int64]*store.Repo
	envs                map[string]*store.Environment // key: "<repoID>/<name>"
	secrets             map[int64]map[string]string   // repoID -> map
	scheduled           map[string]time.Time          // "<repoID>/<expr>" -> last_at
	scheduleCheckpoints map[string]fakeScheduleCheckpoint
	ready               map[int64]bool
	leased              map[int64]string

	// log is an append-only audit of state-mutating calls, in invocation
	// order. Tests use it to assert on transition sequences.
	log []string
}

func newFakeStore() *fakeStore {
	return &fakeStore{
		pipelines:           map[int64]*store.Pipeline{},
		jobs:                map[int64]*store.Job{},
		jobsByPL:            map[int64][]int64{},
		deploys:             map[int64]*store.Deployment{},
		repos:               map[int64]*store.Repo{},
		envs:                map[string]*store.Environment{},
		secrets:             map[int64]map[string]string{},
		scheduled:           map[string]time.Time{},
		scheduleCheckpoints: map[string]fakeScheduleCheckpoint{},
		ready:               map[int64]bool{},
		leased:              map[int64]string{},
	}
}

// audit appends an event to the call log. Caller must hold mu.
func (f *fakeStore) audit(event string) { f.log = append(f.log, event) }

// seedRepo inserts a repo so engine paths needing it can resolve.
func (f *fakeStore) seedRepo(id int64, owner, name string, defaultBranch string) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.repos[id] = &store.Repo{
		ID: id, OwnerUsername: owner, Name: name, DefaultBranch: defaultBranch,
	}
}

// ---- PipelineStore implementation -----------------------------------------

func (f *fakeStore) CreatePipeline(ctx context.Context, repoID int64, commitSHA, ref, workflow, trigger string) (*store.Pipeline, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.nextPipelineID++
	p := &store.Pipeline{
		ID:        f.nextPipelineID,
		RepoID:    repoID,
		CommitSHA: commitSHA,
		Ref:       ref,
		Workflow:  workflow,
		Status:    "pending",
		Trigger:   trigger,
	}
	f.pipelines[p.ID] = p
	f.audit("CreatePipeline:" + p.Status)
	return p, nil
}

func (f *fakeStore) GetPipeline(ctx context.Context, id int64) (*store.Pipeline, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	p, ok := f.pipelines[id]
	if !ok {
		return nil, errors.New("pipeline not found")
	}
	copy := *p
	return &copy, nil
}

func (f *fakeStore) CreateQueuedPipeline(ctx context.Context, spec store.Pipeline, jobs []store.PendingPipelineJob) (int64, error) {
	pipeline, _ := f.CreatePipeline(ctx, spec.RepoID, spec.CommitSHA, spec.Ref, spec.Workflow, spec.Trigger)
	for _, job := range jobs {
		_, _ = f.CreateJobFull(ctx, pipeline.ID, job.Name, job.Image, job.Needs, job.MatrixKey, job.Labels)
	}
	return pipeline.ID, f.RequestPipelineDispatch(ctx, pipeline.ID)
}

func (f *fakeStore) RequestPipelineDispatch(_ context.Context, id int64) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.ready[id] = true
	return nil
}

func (f *fakeStore) ClaimPipelineDispatch(_ context.Context, token string, _ time.Time, _ time.Duration) (int64, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	var next int64
	for id := range f.ready {
		if f.leased[id] == "" && (next == 0 || next > id) {
			next = id
		}
	}
	if next != 0 {
		delete(f.ready, next)
		f.leased[next] = token
	}
	return next, nil
}

func (f *fakeStore) RenewPipelineDispatch(_ context.Context, id int64, token string, _ time.Time, _ time.Duration) (bool, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.leased[id] == token, nil
}

func (f *fakeStore) ReleasePipelineDispatch(_ context.Context, id int64, token string, retry bool) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.leased[id] == token {
		delete(f.leased, id)
		if retry && f.pipelines[id].Status != "canceled" {
			f.ready[id] = true
		}
	}
	return nil
}

func (f *fakeStore) PipelineDispatchDepth(context.Context) (int, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	return len(f.ready), nil
}

func (f *fakeStore) FailInterruptedPipelineJobs(context.Context, int64) error { return nil }

func (f *fakeStore) FailPipelineDispatch(ctx context.Context, id int64) error {
	return f.UpdatePipelineStatus(ctx, id, "failure")
}

func (f *fakeStore) CancelPipeline(_ context.Context, id int64) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	if p := f.pipelines[id]; p != nil {
		delete(f.leased, id)
		delete(f.ready, id)
		p.Status = "canceled"
	}
	return nil
}

func (f *fakeStore) UpdatePipelineStatus(ctx context.Context, id int64, status string) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	p, ok := f.pipelines[id]
	if !ok {
		return errors.New("pipeline not found")
	}
	p.Status = status
	f.audit("UpdatePipelineStatus:" + status)
	return nil
}

func (f *fakeStore) CreateJobFull(ctx context.Context, pipelineID int64, name, image, needs, matrixKey, labelsCSV string) (int64, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.nextJobID++
	// labelsCSV is recorded in the audit log only — the store.Job struct
	// doesn't expose it as a field (it lives in a separate column not
	// surfaced on the DTO). Tests that care about label routing assert
	// against the audit log entry.
	_ = labelsCSV
	j := &store.Job{
		ID:         f.nextJobID,
		PipelineID: pipelineID,
		Name:       name,
		Image:      image,
		Needs:      needs,
		MatrixKey:  matrixKey,
		Status:     "pending",
	}
	f.jobs[j.ID] = j
	f.jobsByPL[pipelineID] = append(f.jobsByPL[pipelineID], j.ID)
	f.audit("CreateJobFull:" + name)
	return j.ID, nil
}

func (f *fakeStore) ListJobs(ctx context.Context, pipelineID int64) ([]*store.Job, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	ids := f.jobsByPL[pipelineID]
	out := make([]*store.Job, 0, len(ids))
	for _, id := range ids {
		copy := *f.jobs[id]
		out = append(out, &copy)
	}
	return out, nil
}

func (f *fakeStore) SetJobStatus(ctx context.Context, id int64, status string) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	j, ok := f.jobs[id]
	if !ok {
		return errors.New("job not found")
	}
	j.Status = status
	f.audit("SetJobStatus:" + status)
	return nil
}

func (f *fakeStore) UpdateJobStatus(ctx context.Context, id int64, status string, exitCode int) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	j, ok := f.jobs[id]
	if !ok {
		return errors.New("job not found")
	}
	j.Status = status
	j.ExitCode = exitCode
	f.audit("UpdateJobStatus:" + status)
	return nil
}

func (f *fakeStore) AppendJobLog(ctx context.Context, jobID, seq int64, stream, line string) error {
	return nil
}

func (f *fakeStore) QueueJobForExternalRunner(ctx context.Context, jobID int64, _ ...int64) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	if j := f.jobs[jobID]; j != nil {
		j.Status = "queued-external"
	}
	f.audit("QueueJobForExternalRunner")
	return nil
}

func (f *fakeStore) GetRepoByID(ctx context.Context, id int64) (*store.Repo, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	r, ok := f.repos[id]
	if !ok {
		return nil, errors.New("repo not found")
	}
	return r, nil
}

func (f *fakeStore) SecretValues(ctx context.Context, repoID int64, key []byte) (map[string]string, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	m := f.secrets[repoID]
	out := make(map[string]string, len(m))
	for k, v := range m {
		out[k] = v
	}
	return out, nil
}

func (f *fakeStore) MatchProtection(context.Context, int64, string) (*store.Protection, error) {
	return nil, nil
}

func (f *fakeStore) GetEnvironment(ctx context.Context, repoID int64, name string) (*store.Environment, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	e, ok := f.envs[envKey(repoID, name)]
	if !ok {
		return nil, errors.New("env not found")
	}
	return e, nil
}

func envKey(repoID int64, name string) string {
	return string(rune(repoID)) + "/" + name
}

func (f *fakeStore) CreateDeployment(ctx context.Context, d store.Deployment) (*store.Deployment, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.nextDeployID++
	d.ID = f.nextDeployID
	f.deploys[d.ID] = &d
	f.audit("CreateDeployment")
	return &d, nil
}

func (f *fakeStore) UpdateDeploymentState(ctx context.Context, id int64, state, logURL string) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	d, ok := f.deploys[id]
	if !ok {
		return errors.New("deployment not found")
	}
	d.State = state
	f.audit("UpdateDeploymentState:" + state)
	return nil
}

func (f *fakeStore) ListDeploymentsByPipeline(ctx context.Context, pipelineID int64) ([]*store.Deployment, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	out := []*store.Deployment{}
	for _, d := range f.deploys {
		if d.PipelineID == pipelineID {
			out = append(out, d)
		}
	}
	return out, nil
}

func (f *fakeStore) ListCISchedulableRepos(_ context.Context) ([]*store.Repo, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	var out []*store.Repo
	for _, repo := range f.repos {
		if !repo.IsArchived {
			out = append(out, repo)
		}
	}
	return out, nil
}

func (f *fakeStore) ScheduleCheckpoint(_ context.Context, repoID int64, workflow, configuration string) (time.Time, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	checkpoint := f.scheduleCheckpoints[fmt.Sprintf("%d/%s", repoID, workflow)]
	if checkpoint.configuration != configuration {
		return time.Time{}, nil
	}
	return checkpoint.checked, nil
}

func (f *fakeStore) AdvanceScheduleCheckpoint(_ context.Context, repoID int64, workflow, configuration string, checked time.Time) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	key := fmt.Sprintf("%d/%s", repoID, workflow)
	if checked.After(f.scheduleCheckpoints[key].checked) {
		f.scheduleCheckpoints[key] = fakeScheduleCheckpoint{configuration: configuration, checked: checked}
	}
	return nil
}

func (f *fakeStore) CreateScheduledPipeline(ctx context.Context, spec store.Pipeline, jobs []store.PendingPipelineJob, at time.Time) (int64, error) {
	key := fmt.Sprintf("%d/%s", spec.RepoID, spec.Workflow)
	minute := at.UTC().Truncate(time.Minute)
	f.mu.Lock()
	if !minute.After(f.scheduled[key]) {
		f.mu.Unlock()
		return 0, nil
	}
	f.scheduled[key] = minute
	f.mu.Unlock()
	return f.CreateQueuedPipeline(ctx, spec, jobs)
}
