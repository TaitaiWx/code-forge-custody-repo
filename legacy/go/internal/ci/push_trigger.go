package ci

import "strings"

// WorkflowGitHubRef returns the full ref for Actions-compatible expressions.
// Existing API and CI environment values retain their stored short branch names.
func WorkflowGitHubRef(ref string) string {
	if ref == "" || strings.HasPrefix(ref, "refs/") {
		return ref
	}
	return "refs/heads/" + ref
}

// GitRefName returns the short name of a branch or tag, including any slashes.
func GitRefName(ref string) string {
	if name, ok := strings.CutPrefix(ref, "refs/heads/"); ok {
		return name
	}
	return strings.TrimPrefix(ref, "refs/tags/")
}

func workflowMatchesPush(workflow *Workflow, ref string, readPaths func() ([]string, error)) (bool, error) {
	triggers, _ := workflow.On.(map[string]any)
	if triggers["push"] == nil {
		return true, nil
	}
	filters, ok := triggers["push"].(map[string]any)
	if !ok {
		return false, nil
	}
	isTag := strings.HasPrefix(ref, "refs/tags/")
	keys := []string{"branches", "branches-ignore", "tags", "tags-ignore"}
	if !isTag {
		keys = append(keys, "paths", "paths-ignore")
	}
	patterns := make(map[string][]string, len(keys))
	for _, key := range keys {
		raw, present := filters[key]
		if !present {
			continue
		}
		values, ok := raw.([]any)
		if !ok || len(values) == 0 {
			return false, nil
		}
		for _, value := range values {
			pattern, ok := value.(string)
			if !ok || !validWorkflowGlob(pattern) || (strings.HasSuffix(key, "-ignore") && strings.HasPrefix(pattern, "!")) {
				return false, nil
			}
			patterns[key] = append(patterns[key], pattern)
		}
	}
	kind, other := "branches", "tags"
	if isTag {
		kind, other = other, kind
	}
	if patterns[kind] == nil && patterns[kind+"-ignore"] == nil &&
		(patterns[other] != nil || patterns[other+"-ignore"] != nil) {
		return false, nil
	}
	if !matchesWorkflowFilters([]string{GitRefName(ref)}, patterns[kind], patterns[kind+"-ignore"]) {
		return false, nil
	}
	if patterns["paths"] == nil && patterns["paths-ignore"] == nil {
		return true, nil
	}
	if readPaths == nil {
		return false, nil
	}
	changed, err := readPaths()
	if err != nil {
		return false, err
	}
	return matchesWorkflowFilters(changed, patterns["paths"], patterns["paths-ignore"]), nil
}
