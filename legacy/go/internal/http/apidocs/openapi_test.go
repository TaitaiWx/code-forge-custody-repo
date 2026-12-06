package apidocs

import (
	"encoding/json"
	"testing"
)

// The OpenAPI spec is a hand-maintained JSON literal: it must stay valid
// JSON and document the AI endpoints the UI and API clients call.
func TestOpenAPISpec_ValidAndCoversAIEndpoints(t *testing.T) {
	t.Parallel()
	var spec struct {
		Paths map[string]map[string]any `json:"paths"`
	}
	if err := json.Unmarshal([]byte(openAPISpec), &spec); err != nil {
		t.Fatalf("openAPISpec is not valid JSON: %v", err)
	}
	for _, p := range []string{
		"/api/repos/{owner}/{name}/prs/{number}/ai-review",
		"/api/repos/{owner}/{name}/prs/{number}/ai-nudge",
		"/api/repos/{owner}/{name}/ai/risk-files",
	} {
		if _, ok := spec.Paths[p]["post"]; !ok {
			t.Errorf("spec is missing POST %s", p)
		}
	}
}
