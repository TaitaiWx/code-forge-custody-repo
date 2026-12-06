package githttp

import (
	"strings"
	"testing"
)

func TestParseCheckPushLines(t *testing.T) {
	t.Parallel()
	old := strings.Repeat("a", 40)
	newSHA := strings.Repeat("b", 40)
	refs := []string{
		"refs/heads/main",
		`refs/heads/quo"te`,
		`refs/heads/x","repo_id":1,"ref":"refs/tags/evil`,
		`refs/heads/back\slash\n\"`,
		"refs/heads/ünïcødé/分支/🚀",
		"refs/heads/a=b=c",
	}
	for _, ref := range refs {
		body := "repo_id=42\nold=" + old + "\nnew=" + newSHA + "\nref=" + ref + "\npusher=alice\n"
		got, err := parseCheckPushLines(body)
		if err != nil {
			t.Fatalf("ref %q: %v", ref, err)
		}
		if got.RepoID != 42 || got.Old != old || got.New != newSHA || got.Ref != ref || got.Pusher != "alice" {
			t.Errorf("ref %q: parsed %+v", ref, got)
		}
	}

	bad := map[string]string{
		"duplicate ref":     "repo_id=1\nold=a\nnew=b\nref=refs/heads/x\nref=refs/tags/y\n",
		"duplicate repo_id": "repo_id=1\nold=a\nnew=b\nref=refs/heads/x\nrepo_id=2\n",
		"missing ref":       "repo_id=1\nold=a\nnew=b\n",
		"bad repo_id":       "repo_id=1x\nold=a\nnew=b\nref=r\n",
		"malformed line":    "repo_id=1\nold=a\nnew=b\nref=r\ngarbage\n",
		"invalid utf8":      "repo_id=1\nold=a\nnew=b\nref=\xff\xfe\n",
	}
	for name, body := range bad {
		if _, err := parseCheckPushLines(body); err == nil {
			t.Errorf("%s: expected error", name)
		}
	}
}
