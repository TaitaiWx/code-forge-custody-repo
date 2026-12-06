package ci

import "testing"

func TestParseComposite(t *testing.T) {
	yaml := `
inputs:
  greeting:
    default: hello
  who:
    default: world
steps:
  - name: greet
    run: echo "${{ inputs.greeting }} ${{ inputs.who }}"
`
	c, err := ParseComposite([]byte(yaml))
	if err != nil {
		t.Fatalf("parse: %v", err)
	}
	if len(c.Steps) != 1 {
		t.Fatalf("want 1 step, got %d", len(c.Steps))
	}
	if c.Inputs["greeting"].Default != "hello" {
		t.Errorf("default greeting wrong: %+v", c.Inputs)
	}
}

func TestSubstInputsUsesDefaults(t *testing.T) {
	got := SubstInputs("${{ inputs.greeting }} world",
		map[string]CompositeInput{"greeting": {Default: "hi"}}, nil)
	if got != "hi world" {
		t.Errorf("want 'hi world', got %q", got)
	}
}

func TestSubstInputsWithOverride(t *testing.T) {
	got := SubstInputs("${{ inputs.greeting }} ${{inputs.who}}",
		map[string]CompositeInput{"greeting": {Default: "hi"}, "who": {Default: "there"}},
		map[string]string{"who": "alice"})
	if got != "hi alice" {
		t.Errorf("want 'hi alice', got %q", got)
	}
}

func TestParseCompositeRejectsEmpty(t *testing.T) {
	if _, err := ParseComposite([]byte(`inputs: {}`)); err == nil {
		t.Error("expected error for steps-less composite")
	}
}
