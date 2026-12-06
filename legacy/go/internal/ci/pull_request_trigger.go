package ci

import (
	"context"
	"path"
	"slices"
	"strings"

	"github.com/fengwenxuan/forged/internal/store"
)

type PullRequestEvent struct {
	SourceBranch string
	TargetBranch string
	HeadSHA      string
	Action       string
	Paths        []string
}

// TriggerPullRequest queues workflows selected using the target branch and
// PR diff, and loads the workflow from the immutable source commit.
func (e *Engine) TriggerPullRequest(ctx context.Context, repo *store.Repo, event PullRequestEvent) (int64, error) {
	return e.triggerWith(ctx, repo, event.SourceBranch, event.HeadSHA, "pull_request", func(workflow *Workflow) bool {
		return event.matches(workflow)
	})
}

func (event PullRequestEvent) matches(workflow *Workflow) bool {
	declared := workflow.Triggers()
	if !slices.Contains(declared, "pull_request") && !slices.Contains(declared, "*") && !slices.Contains(declared, "any") {
		return false
	}
	on, _ := workflow.On.(map[string]any)
	var filters map[string]any
	if raw := on["pull_request"]; raw != nil {
		var valid bool
		filters, valid = raw.(map[string]any)
		if !valid {
			return false
		}
	}
	patterns := make(map[string][]string, len(filters))
	for name, raw := range filters {
		switch name {
		case "types", "branches", "branches-ignore", "paths", "paths-ignore":
		default:
			// Ignore the workflow if we cannot honor a requested restriction.
			return false
		}
		values, ok := raw.([]any)
		if !ok || len(values) == 0 {
			return false
		}
		for _, value := range values {
			pattern, ok := value.(string)
			if !ok || pattern == "" {
				return false
			}
			if name != "types" && !validWorkflowGlob(pattern) {
				return false
			}
			patterns[name] = append(patterns[name], pattern)
		}
	}
	actions := patterns["types"]
	if len(actions) == 0 {
		actions = []string{"opened", "reopened", "synchronize"}
	}
	return slices.Contains(actions, event.Action) &&
		matchesWorkflowFilters([]string{event.TargetBranch}, patterns["branches"], patterns["branches-ignore"]) &&
		matchesWorkflowFilters(event.Paths, patterns["paths"], patterns["paths-ignore"])
}

func validWorkflowGlob(pattern string) bool {
	pattern = strings.TrimPrefix(pattern, "!")
	if pattern == "" {
		return false
	}
	for _, part := range strings.Split(pattern, "/") {
		if _, err := path.Match(part, ""); err != nil {
			return false
		}
	}
	return true
}

func matchesWorkflowFilters(values, include, exclude []string) bool {
	if len(include) == 0 && len(exclude) == 0 {
		return true
	}
	for _, value := range values {
		if (len(include) == 0 || matchesWorkflowPatterns(value, include)) && !matchesWorkflowPatterns(value, exclude) {
			return true
		}
	}
	return false
}

func matchesWorkflowPatterns(value string, patterns []string) bool {
	matched := false
	for _, pattern := range patterns {
		glob, negated := strings.CutPrefix(pattern, "!")
		if workflowGlob(glob, value) {
			matched = !negated
		}
	}
	return matched
}

// workflowGlob uses path.Match for each component. A component consisting of
// "**" matches any count of slash-separated components, including zero.
func workflowGlob(pattern, name string) bool {
	patternParts := strings.Split(pattern, "/")
	nameParts := strings.Split(name, "/")
	matches := make([]bool, len(nameParts)+1)
	matches[0] = true
	for _, part := range patternParts {
		if part == "**" {
			for i := 1; i < len(matches); i++ {
				matches[i] = matches[i] || matches[i-1]
			}
			continue
		}
		for i := len(nameParts); i > 0; i-- {
			ok, _ := path.Match(part, nameParts[i-1])
			matches[i] = matches[i-1] && ok
		}
		matches[0] = false
	}
	return matches[len(nameParts)]
}
