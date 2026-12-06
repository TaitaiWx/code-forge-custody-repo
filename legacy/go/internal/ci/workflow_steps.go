package ci

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"strings"
)

func validateStepConditions(steps []Step) error {
	for i, step := range steps {
		if _, err := EvalIf(step.If, GithubContext{}, nil, false); err != nil {
			return fmt.Errorf("step %d if: %w", i+1, err)
		}
	}
	return nil
}

func resolveWorkspaceSteps(work string, steps []Step) ([]Step, error) {
	root, err := os.OpenRoot(work)
	if err != nil {
		return nil, err
	}
	defer root.Close()
	return ResolveWorkflowSteps(root.FS(), steps)
}

// ResolveWorkflowSteps expands supported actions within the job checkout.
func ResolveWorkflowSteps(source fs.FS, steps []Step) ([]Step, error) {
	var resolved []Step
	for _, step := range steps {
		if (strings.TrimSpace(step.Run) != "") == (strings.TrimSpace(step.Uses) != "") {
			return nil, fmt.Errorf("step %q must specify exactly one of run or uses", step.Name)
		}
		if step.Uses == "" || IsWorkflowCache(step.Uses) {
			resolved = append(resolved, step)
			continue
		}
		if translated, ok := TranslateUses(step.Uses, step.With); ok {
			step.Run = translated
			step.Name = nonEmpty(step.Name, "uses: "+step.Uses)
			resolved = append(resolved, step)
			continue
		}
		rel, local := strings.CutPrefix(step.Uses, "./")
		if !local || !fs.ValidPath(rel) || rel == "." {
			return nil, fmt.Errorf("unsupported step reference %q", step.Uses)
		}
		data, err := fs.ReadFile(source, rel)
		if err != nil {
			return nil, fmt.Errorf("read composite step: %w", err)
		}
		composite, err := ParseComposite(data)
		if err != nil {
			return nil, err
		}
		var group *stepConditionGroup
		if step.If != "" {
			group = &stepConditionGroup{expression: step.If}
		}
		for _, sub := range composite.Steps {
			if sub.Uses != "" || strings.TrimSpace(sub.Run) == "" {
				return nil, errors.New("composite steps must specify run and cannot specify nested uses")
			}
			sub.Name = SubstInputs(sub.Name, composite.Inputs, step.With)
			sub.Run = SubstInputs(sub.Run, composite.Inputs, step.With)
			env := make(map[string]string, len(step.Env)+len(sub.Env))
			for k, v := range step.Env {
				env[k] = v
			}
			for k, v := range sub.Env {
				env[k] = SubstInputs(v, composite.Inputs, step.With)
			}
			sub.Env = env
			if group != nil {
				if sub.If != "" {
					return nil, errors.New("a conditional composite cannot also contain a conditional step")
				}
				sub.conditionGroup = group
			}
			sub.ContinueOnError = sub.ContinueOnError || step.ContinueOnError
			resolved = append(resolved, sub)
		}
	}
	conditions := conditionContext{declaredCacheHits: make(map[string]bool)}
	for i, step := range resolved {
		expression := step.If
		if step.conditionGroup != nil {
			expression = step.conditionGroup.expression
		}
		if _, err := conditions.evaluateExpression(expression); err != nil {
			return nil, fmt.Errorf("step %d if: %w", i+1, err)
		}
		if IsWorkflowCache(step.Uses) && step.ID != "" {
			conditions.declaredCacheHits["steps."+step.ID+".outputs.cache-hit"] = true
		}
	}
	return resolved, nil
}
