package aiapi

import (
	"testing"
)

// ---------------- pure helpers ----------------

func TestIsTestPath(t *testing.T) {
	t.Parallel()
	yes := []string{"a/b_test.go", "src/x.test.ts", "src/x.spec.tsx", "pkg/test_mod.py", "m_test.py", "FooTest.java", "web/__tests__/a.ts", "tests/helpers.rs"}
	no := []string{"a/b.go", "src/x.ts", "pkg/mod.py", "Foo.java", "contest.go"}
	for _, p := range yes {
		if !isTestPath(p) {
			t.Errorf("isTestPath(%q) = false", p)
		}
	}
	for _, p := range no {
		if isTestPath(p) {
			t.Errorf("isTestPath(%q) = true", p)
		}
	}
}

func TestTestPairCandidates(t *testing.T) {
	t.Parallel()
	cases := map[string]string{
		"pkg/a.go":                 "pkg/a_test.go",
		"m/x.py":                   "m/test_x.py",
		"src/c.tsx":                "src/c.test.tsx",
		"src/main/java/p/Foo.java": "src/test/java/p/FooTest.java",
		"lib/thing.rb":             "spec/thing_spec.rb",
	}
	for in, want := range cases {
		found := false
		for _, c := range testPairCandidates(in) {
			if c == want {
				found = true
			}
		}
		if !found {
			t.Errorf("testPairCandidates(%q) missing %q: %v", in, want, testPairCandidates(in))
		}
	}
	if testPairCandidates("README.md") != nil {
		t.Error("markdown should have no test pair")
	}
}

func TestPatchLineCounts(t *testing.T) {
	t.Parallel()
	add, del := patchLineCounts("--- a/x\n+++ b/x\n@@ -1 +1,2 @@\n-old\n+new\n+more\n ctx")
	if add != 2 || del != 1 {
		t.Errorf("counts: +%d -%d", add, del)
	}
}
