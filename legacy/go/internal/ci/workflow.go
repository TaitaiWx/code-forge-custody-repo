// Package ci is the workflow scheduler + runner.
//
// Workflow YAML format (GitHub Actions compatible subset):
//
//	name: build
//	on: [push]
//	jobs:
//	  test:
//	    runs-on: ubuntu-latest
//	    image: golang:1.26              # explicit override
//	    needs: [lint]                   # dependency (runs after lint succeeds)
//	    strategy:
//	      matrix:
//	        go: ['1.25', '1.26']
//	        os: [ubuntu, alpine]
//	    env:
//	      FOO: bar
//	    steps:
//	      - run: go test ./...
//	      - name: print matrix
//	        run: echo "go=${{ matrix.go }} os=${{ matrix.os }}"
//
// Trigger: every push to a branch loads `.forge/workflow.yaml` (or `.forge/workflow.yml`,
// or `.github/workflows/<any>.yaml`), creates a Pipeline + Jobs (with matrix expansion),
// and runs them topologically per `needs`.
package ci

import (
	"fmt"
	"sort"
	"strings"
	"time"

	"gopkg.in/yaml.v3"
)

type Workflow struct {
	Name            string            `yaml:"name"`
	On              any               `yaml:"on"`
	Env             map[string]string `yaml:"env"`
	Jobs            map[string]Job    `yaml:"jobs"`
	ScheduleCatchUp bool              `yaml:"schedule-catch-up"`
}

const maxWorkflowJobs = 1024

type Job struct {
	// RunsOn accepts either a single string ("ubuntu-latest") or a list
	// (["self-hosted", "linux", "x64"]). Use Labels() to get the parsed slice.
	// GitHub Actions docs allow both forms; we keep this `any` so YAML parsing
	// is forgiving — pinning to string would reject every self-hosted workflow.
	RunsOn         any               `yaml:"runs-on"`
	Image          string            `yaml:"image"`
	Needs          any               `yaml:"needs"` // string or []string
	If             yaml.Node         `yaml:"if"`    // only step-level conditions are supported
	Strategy       *Strategy         `yaml:"strategy"`
	Env            map[string]string `yaml:"env"`
	Steps          []Step            `yaml:"steps"`
	TimeoutMinutes int               `yaml:"timeout-minutes"` // 0 = engine default (60m)
	// Environment can be a string ("staging") or a map ({name: ..., url: ...}).
	// When set, the job creates a Deployment row in the named environment;
	// the deployment's state mirrors the job's lifecycle.
	Environment any `yaml:"environment"`

	// When controls how the job is triggered:
	//   "" / "on_success" — default; runs as soon as deps satisfied
	//   "manual"          — pipeline pauses on this job until POST
	//                       /pipelines/{id}/jobs/{job}/trigger releases it.
	//                       Same UX as GitLab "manual" jobs: useful for
	//                       deploys gated on a human click.
	When string `yaml:"when"`

	// Services: GitHub-Actions-compatible service-container syntax. Each key
	// becomes a sidecar container reachable by that hostname from the job's
	// main container.
	//
	//   services:
	//     postgres:
	//       image: postgres:15
	//       env:
	//         POSTGRES_PASSWORD: dev
	//       ports: ["5432:5432"]   # optional; usually omitted because the
	//                              # job container reaches it by DNS name
	//                              # ("postgres") within the job's docker
	//                              # network.
	//
	// Services only run in Docker mode. In exec mode they are logged as a
	// warning and skipped, so the workflow YAML stays portable.
	Services map[string]Service `yaml:"services"`
}

// Service describes one sidecar container for a job. The shape mirrors
// GitHub Actions' services: block to keep workflow YAML portable. Only the
// fields actually used by forged are listed; unknown keys parse but are
// ignored (yaml.v3 default).
type Service struct {
	Image   string            `yaml:"image"`
	Env     map[string]string `yaml:"env"`
	Ports   []string          `yaml:"ports"`   // "host:container" or "container"
	Options string            `yaml:"options"` // extra raw `docker run` args
	// Credentials.username/password could be added here when forged adds
	// support for private registry pulls — out of scope for migration 0020.
}

// Labels returns the parsed `runs-on:` list. A bare string becomes a 1-element
// slice; a YAML array becomes the slice directly. Returns nil when unset.
// All labels are lowercased + trimmed for consistent matching against runner
// label sets.
func (j Job) Labels() []string {
	collect := func(s string) []string {
		out := []string{}
		for _, raw := range strings.FieldsFunc(s, func(r rune) bool { return r == ',' || r == ' ' }) {
			if t := strings.ToLower(strings.TrimSpace(raw)); t != "" {
				out = append(out, t)
			}
		}
		return out
	}
	switch v := j.RunsOn.(type) {
	case string:
		return collect(v)
	case []any:
		out := make([]string, 0, len(v))
		for _, e := range v {
			if s, ok := e.(string); ok {
				if t := strings.ToLower(strings.TrimSpace(s)); t != "" {
					out = append(out, t)
				}
			}
		}
		return out
	}
	return nil
}

// RunsOnString returns the legacy string form of runs-on for callers that
// still expect "ubuntu-latest"-style input (e.g., mapRunsOn that picks the
// docker image based on the label). Returns "" if runs-on is a list.
func (j Job) RunsOnString() string {
	if s, ok := j.RunsOn.(string); ok {
		return s
	}
	// For list form, return the first label so legacy mapRunsOn at least has
	// something to work with — "self-hosted" goes through unchanged, and any
	// real OS label ("linux") gets the default image.
	if labels := j.Labels(); len(labels) > 0 {
		return labels[0]
	}
	return ""
}

// IsManual reports whether the job is gated on a manual trigger. Manual
// jobs are written to the store as 'manual_pending' and the engine pauses
// the pipeline until a user POSTs to the trigger endpoint.
func (j Job) IsManual() bool {
	return strings.EqualFold(strings.TrimSpace(j.When), "manual")
}

// IsSelfHosted is true when any label in runs-on is "self-hosted" — that's
// GitHub's reserved tag for "do not run this in our hosted runners; only an
// external runner with this tag may claim me". forged uses it the same way:
// the in-process worker skips these; only POST /api/runners/claim picks them
// up.
func (j Job) IsSelfHosted() bool {
	for _, l := range j.Labels() {
		if l == "self-hosted" {
			return true
		}
	}
	return false
}

// EnvironmentName extracts the environment name from either a bare string
// ("staging") or a map ({name: "staging", url: "..."}). Returns "" if unset.
func (j Job) EnvironmentName() string {
	switch v := j.Environment.(type) {
	case string:
		return v
	case map[string]any:
		if n, ok := v["name"].(string); ok {
			return n
		}
	}
	return ""
}

type Strategy struct {
	Matrix map[string][]any `yaml:"matrix"`
}

type Step struct {
	Name             string            `yaml:"name"`
	ID               string            `yaml:"id"`
	If               string            `yaml:"if"`
	Run              string            `yaml:"run"`
	Uses             string            `yaml:"uses"` // local composite ./path.yaml OR GitHub Actions reference
	Env              map[string]string `yaml:"env"`
	With             map[string]string `yaml:"with"`
	WorkingDirectory string            `yaml:"working-directory"`
	Shell            string            `yaml:"shell"`
	ContinueOnError  bool              `yaml:"continue-on-error"`
	conditionGroup   *stepConditionGroup
}

// Composite represents a reusable composite workflow (loaded via `uses:`).
//
//	inputs:
//	  greeting: { default: "hello" }
//	steps:
//	  - run: echo "${{ inputs.greeting }} world"
type Composite struct {
	Inputs map[string]CompositeInput `yaml:"inputs"`
	Steps  []Step                    `yaml:"steps"`
}

type CompositeInput struct {
	Default     string `yaml:"default"`
	Description string `yaml:"description"`
}

func ParseComposite(data []byte) (*Composite, error) {
	var c Composite
	if err := yaml.Unmarshal(data, &c); err != nil {
		return nil, fmt.Errorf("parse composite: %w", err)
	}
	if len(c.Steps) == 0 {
		return nil, fmt.Errorf("composite has no steps")
	}
	if err := validateStepConditions(c.Steps); err != nil {
		return nil, err
	}
	return &c, nil
}

// SubstInputs replaces ${{ inputs.<key> }} with the corresponding value.
// `with` overrides any default; missing keys fall back to the input default.
func SubstInputs(s string, inputs map[string]CompositeInput, with map[string]string) string {
	if s == "" {
		return s
	}
	for k, def := range inputs {
		v, ok := with[k]
		if !ok {
			v = def.Default
		}
		s = strings.ReplaceAll(s, "${{ inputs."+k+" }}", v)
		s = strings.ReplaceAll(s, "${{inputs."+k+"}}", v)
	}
	return s
}

func (w *Workflow) Triggers() []string {
	switch v := w.On.(type) {
	case string:
		return []string{v}
	case []any:
		out := make([]string, 0, len(v))
		for _, e := range v {
			if s, ok := e.(string); ok {
				out = append(out, s)
			}
		}
		return out
	case map[string]any:
		out := make([]string, 0, len(v))
		for k := range v {
			out = append(out, k)
		}
		return out
	}
	return []string{"push"}
}

func (j Job) NeedsList() []string {
	switch v := j.Needs.(type) {
	case string:
		if v == "" {
			return nil
		}
		return []string{v}
	case []any:
		out := make([]string, 0, len(v))
		for _, e := range v {
			if s, ok := e.(string); ok {
				out = append(out, s)
			}
		}
		return out
	}
	return nil
}

func ParseWorkflow(data []byte) (*Workflow, error) {
	var w Workflow
	if err := yaml.Unmarshal(data, &w); err != nil {
		return nil, fmt.Errorf("parse workflow: %w", err)
	}
	if len(w.Jobs) == 0 {
		return nil, fmt.Errorf("workflow has no jobs")
	}
	if err := w.validateJobs(); err != nil {
		return nil, err
	}
	return &w, nil
}

func (w *Workflow) validateJobs() error {
	remaining := maxWorkflowJobs
	for name, j := range w.Jobs {
		if j.If.Kind != 0 {
			return fmt.Errorf("job %q uses an unsupported job-level if condition", name)
		}
		switch strings.ToLower(strings.TrimSpace(j.When)) {
		case "", "on_success", "manual":
		default:
			return fmt.Errorf("job %q uses unsupported when value %q", name, j.When)
		}
		if len(j.Steps) == 0 {
			return fmt.Errorf("job %q has no steps", name)
		}
		if err := validateStepConditions(j.Steps); err != nil {
			return fmt.Errorf("job %q: %w", name, err)
		}
		matches, err := j.matrixSize(remaining)
		if err != nil {
			return fmt.Errorf("job %q: %w", name, err)
		}
		remaining -= matches
	}

	const (
		visiting = 1
		visited  = 2
	)
	seen := make(map[string]int, len(w.Jobs))
	var visit func(string) error
	visit = func(name string) error {
		switch seen[name] {
		case visiting:
			return fmt.Errorf("cyclic job dependency involving %q", name)
		case visited:
			return nil
		}
		job, ok := w.Jobs[name]
		if !ok {
			return fmt.Errorf("unknown job %q in dependency list", name)
		}
		needs := job.NeedsList()
		switch raw := job.Needs.(type) {
		case nil, string:
		case []any:
			if len(needs) != len(raw) {
				return fmt.Errorf("job %q requires string dependency names", name)
			}
		default:
			return fmt.Errorf("job %q requires a dependency name or a list of names", name)
		}
		seen[name] = visiting
		for _, dependency := range needs {
			if err := visit(dependency); err != nil {
				return fmt.Errorf("job %q: %w", name, err)
			}
		}
		seen[name] = visited
		return nil
	}
	for name := range w.Jobs {
		if err := visit(name); err != nil {
			return err
		}
	}
	return nil
}

func (j Job) matrixSize(limit int) (int, error) {
	count := 1
	if j.Strategy != nil {
		for axis, values := range j.Strategy.Matrix {
			if len(values) == 0 {
				return 0, fmt.Errorf("matrix axis %q has no values", axis)
			}
			if count > limit/len(values) {
				return 0, fmt.Errorf("workflow exceeds the %d expanded-job limit", maxWorkflowJobs)
			}
			count *= len(values)
		}
	}
	if count > limit {
		return 0, fmt.Errorf("workflow exceeds the %d expanded-job limit", maxWorkflowJobs)
	}
	return count, nil
}

// MatrixCombo represents one combination of matrix variables.
type MatrixCombo struct {
	Key  string            // sortable name like "go=1.26 os=alpine"
	Vars map[string]string // {"go":"1.26", "os":"alpine"}
}

// ExpandMatrix returns the matrix expansion of a job. If no matrix is set,
// returns a single empty combo.
func (j Job) ExpandMatrix() []MatrixCombo {
	return j.expandMatrix(func(value any) string { return fmt.Sprintf("%v", value) })
}

// FindMatrix matches a claimed key to the original Go expansion or the fixed
// numeric time zones used by the Rust planner. Both keys are generated from
// the workflow's decoded matrix values.
func (j Job) FindMatrix(key string) map[string]string {
	find := func(combos []MatrixCombo) map[string]string {
		for _, combo := range combos {
			if combo.Key == key {
				return combo.Vars
			}
		}
		return nil
	}
	if vars := find(j.ExpandMatrix()); vars != nil {
		return vars
	}
	return find(j.expandMatrix(func(value any) string {
		return fmt.Sprintf("%v", fixedMatrixTimeZones(value))
	}))
}

func fixedMatrixTimeZones(value any) any {
	switch value := value.(type) {
	case time.Time:
		// YAML's date-only, unzoned and Z forms use time.UTC. A numeric
		// offset, including zero, uses Local or a separate fixed location.
		if value.Location() != time.UTC {
			_, offset := value.Zone()
			return value.In(time.FixedZone("", offset))
		}
		return value
	case []any:
		fixed := make([]any, len(value))
		for i, item := range value {
			fixed[i] = fixedMatrixTimeZones(item)
		}
		return fixed
	case map[string]any:
		fixed := make(map[string]any, len(value))
		for key, item := range value {
			fixed[key] = fixedMatrixTimeZones(item)
		}
		return fixed
	case map[any]any:
		fixed := make(map[any]any, len(value))
		for key, item := range value {
			fixed[key] = fixedMatrixTimeZones(item)
		}
		return fixed
	default:
		return value
	}
}

func (j Job) expandMatrix(render func(any) string) []MatrixCombo {
	if j.Strategy == nil || len(j.Strategy.Matrix) == 0 {
		return []MatrixCombo{{Key: "", Vars: map[string]string{}}}
	}
	keys := make([]string, 0, len(j.Strategy.Matrix))
	for k := range j.Strategy.Matrix {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	combos := []MatrixCombo{{Vars: map[string]string{}}}
	for _, k := range keys {
		var next []MatrixCombo
		for _, v := range j.Strategy.Matrix[k] {
			str := render(v)
			for _, c := range combos {
				nc := MatrixCombo{Vars: copyVars(c.Vars)}
				nc.Vars[k] = str
				next = append(next, nc)
			}
		}
		combos = next
	}
	for i := range combos {
		var parts []string
		for _, k := range keys {
			parts = append(parts, fmt.Sprintf("%s=%s", k, combos[i].Vars[k]))
		}
		combos[i].Key = strings.Join(parts, " ")
	}
	return combos
}

func copyVars(m map[string]string) map[string]string {
	out := make(map[string]string, len(m))
	for k, v := range m {
		out[k] = v
	}
	return out
}

// SubstMatrix replaces ${{ matrix.<key> }} with the corresponding value.
func SubstMatrix(s string, vars map[string]string) string {
	if s == "" || len(vars) == 0 {
		return s
	}
	for k, v := range vars {
		s = strings.ReplaceAll(s, "${{ matrix."+k+" }}", v)
		s = strings.ReplaceAll(s, "${{matrix."+k+"}}", v)
	}
	return s
}

// SubstSecrets replaces ${{ secrets.<NAME> }} with the corresponding decrypted value.
// Used by the CI engine before passing the step script + env to the executor.
func SubstSecrets(s string, secrets map[string]string) string {
	if s == "" || len(secrets) == 0 {
		return s
	}
	for k, v := range secrets {
		s = strings.ReplaceAll(s, "${{ secrets."+k+" }}", v)
		s = strings.ReplaceAll(s, "${{secrets."+k+"}}", v)
	}
	return s
}
