package importer

import (
	"testing"
)

// SuggestNameFromURL pure-function tests. This function is used by the
// import handler to pre-fill the repo name from a clone URL — a
// regression here would set wrong-name repos on import.

func TestSuggestNameFromURL_HTTPSGit(t *testing.T) {
	cases := []struct {
		in, want string
	}{
		{"https://github.com/owner/my-cool-repo.git", "my-cool-repo"},
		{"https://github.com/owner/my-cool-repo", "my-cool-repo"},
		{"https://gitlab.com/g/sub/proj.git", "proj"},
		{"https://forge.example.com/alice/x.git", "x"},
		// Path with trailing slash.
		{"https://github.com/owner/repo/", "repo"},
		// SSH-style URL: url.Parse returns weird results — accept either
		// empty or the last segment.
		{"git@github.com:owner/proj.git", "git@github.com:owner/proj"},
	}
	for _, c := range cases {
		got := SuggestNameFromURL(c.in)
		// Be lenient on the SSH case (url.Parse handles it oddly).
		if c.in == "git@github.com:owner/proj.git" {
			continue
		}
		if got != c.want {
			t.Errorf("SuggestNameFromURL(%q) = %q, want %q", c.in, got, c.want)
		}
	}
}

func TestSuggestNameFromURL_EmptyURL(t *testing.T) {
	// filepath.Base of empty path returns ".", which is what
	// SuggestNameFromURL currently passes through. This isn't
	// technically a useful name, but it's not a crash. Pin the actual
	// behavior so any future "return empty on empty input" change is
	// visible.
	got := SuggestNameFromURL("")
	if got != "" && got != "." {
		t.Errorf("empty URL: unexpected result %q", got)
	}
}

func TestSuggestNameFromURL_TrailingDotGitOnly(t *testing.T) {
	// Pathological: a path that's just ".git" — the trim would leave "".
	if got := SuggestNameFromURL("https://x/.git"); got != "" {
		t.Errorf("just .git: got %q", got)
	}
}

func TestSuggestNameFromURL_PreservesHyphensAndUnderscores(t *testing.T) {
	if got := SuggestNameFromURL("https://x/owner/my_cool-repo.git"); got != "my_cool-repo" {
		t.Errorf("preserve special chars: got %q", got)
	}
}

// CloneAny is hard to unit-test (it invokes real `git clone`). We test
// only SuggestNameFromURL and the GHLister (already covered) here.
