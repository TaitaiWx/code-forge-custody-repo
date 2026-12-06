package git

import (
	"sort"
	"testing"
)

func TestParseCodeownersBasic(t *testing.T) {
	body := `
# CODEOWNERS file
*.go @alice
docs/   @bob @carol
/cmd/forged/ @alice @bob

# blank line and comment above
src/auth/** @security
`
	rules := ParseCodeowners(body)
	if len(rules) != 4 {
		t.Fatalf("want 4 rules, got %d", len(rules))
	}
	// First rule: *.go -> alice
	if rules[0].Pattern != "*.go" || len(rules[0].Owners) != 1 || rules[0].Owners[0] != "alice" {
		t.Errorf("first rule wrong: %+v", rules[0])
	}
	if rules[1].Pattern != "docs/" || len(rules[1].Owners) != 2 {
		t.Errorf("second rule wrong: %+v", rules[1])
	}
}

func TestMatchOwners(t *testing.T) {
	rules := ParseCodeowners(`
*.go @alice
src/auth/** @security
/cmd/forged/ @ops
`)
	matched, err := MatchedCodeownerRules(t.Context(), rules, []string{
		"main.go",
		"src/auth/login.go",  // matches both *.go (alice) and src/auth/** (security) — last-wins -> security
		"cmd/forged/main.go", // matches /cmd/forged/ (ops) and *.go (alice) — last-wins -> ops? actually order matters
		"README.md",
	})
	if err != nil {
		t.Fatal(err)
	}
	var got []string
	for _, rule := range matched {
		got = append(got, rule.Owners...)
	}
	sort.Strings(got)
	// We expect at least alice and security to be present.
	if !contains(got, "alice") {
		t.Errorf("expected alice in owners, got %v", got)
	}
	if !contains(got, "security") {
		t.Errorf("expected security in owners, got %v", got)
	}
}

func TestGlobMatch(t *testing.T) {
	cases := []struct {
		pattern, file string
		want          bool
	}{
		{"*.go", "main.go", true},
		{"*.go", "subdir/main.go", true}, // base matches
		{"docs/", "docs/x.md", true},     // dir rule
		{"docs/", "x/docs/", false},      // not under docs/
		{"src/auth/**", "src/auth/login.go", true},
		{"src/auth/**", "src/other/x.go", false},
		{"src/**/token?.go", "src/token1.go", true},
		{"src/**/token?.go", "src/deep/auth/token2.go", true},
		{"src/**/token?.go", "src/deep/auth/token23.go", false},
		{"/cmd/", "cmd/forged/main.go", true}, // anchored dir rule (with leading /)
	}
	for _, c := range cases {
		got := globMatch(c.pattern, c.file)
		if got != c.want {
			t.Errorf("globMatch(%q, %q): want %v got %v", c.pattern, c.file, c.want, got)
		}
	}
}

func TestParseCodeownersSkipsEmptyAndComments(t *testing.T) {
	body := `# only comment

# another comment
   `
	if rules := ParseCodeowners(body); len(rules) != 0 {
		t.Errorf("empty file should yield 0 rules, got %d", len(rules))
	}
}

func contains(slice []string, s string) bool {
	for _, x := range slice {
		if x == s {
			return true
		}
	}
	return false
}
