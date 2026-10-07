package http

import (
	"context"
	"io"
	"net/http"
	"strconv"
	"strings"
	"testing"
	"time"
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

// TestCheckPush_RefInjectionCannotBypassProtection drives the endpoint with
// the exact payload the pre-receive hook emits. A ref crafted to break out of
// the old shell-built JSON ("…","ref":"v1") must be evaluated as the literal
// branch name it is, so a catch-all protection still rejects it.
func TestCheckPush_RefInjectionCannotBypassProtection(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.h.InternalToken = "tok"
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{"name": "prot", "is_private": false}, nil)
	repo, err := th.store.GetRepo(context.Background(), "alice", "prot")
	if err != nil {
		t.Fatalf("get repo: %v", err)
	}
	if _, err := th.store.CreateProtection(context.Background(), repo.ID, "*", true, true, true); err != nil {
		t.Fatalf("create protection: %v", err)
	}

	post := func(contentType, body string) (int, string) {
		req, _ := http.NewRequest("POST", th.srv.URL+"/internal/check-push", strings.NewReader(body))
		req.Header.Set("X-Forged-Internal-Token", "tok")
		req.Header.Set("Content-Type", contentType)
		resp, err := (&http.Client{Timeout: 10 * time.Second}).Do(req)
		if err != nil {
			t.Fatalf("post: %v", err)
		}
		defer resp.Body.Close()
		b, _ := io.ReadAll(resp.Body)
		return resp.StatusCode, string(b)
	}

	old := strings.Repeat("0", 40)
	newSHA := strings.Repeat("c", 40)
	id := strconv.FormatInt(repo.ID, 10)
	evilRef := `refs/heads/x","ref":"v1`

	st, body := post("text/plain; charset=utf-8",
		"repo_id="+id+"\nold="+old+"\nnew="+newSHA+"\nref="+evilRef+"\npusher=alice\n")
	if st != http.StatusForbidden || !strings.Contains(body, `x","ref":"v1`) {
		t.Errorf("crafted ref: status=%d body=%q, want 403 naming the literal branch", st, body)
	}

	st, _ = post("text/plain", "repo_id="+id+"\nold="+old+"\nnew="+newSHA+"\nref=refs/heads/x\nref=v1\n")
	if st != http.StatusBadRequest {
		t.Errorf("duplicate field: status=%d, want 400", st)
	}

	st, _ = post("text/plain", "repo_id="+id+"\nold="+old+"\nnew="+newSHA+"\nref=refs/tags/v1\n")
	if st != http.StatusOK {
		t.Errorf("tag push: status=%d, want 200", st)
	}

	// JSON is still accepted for properly-encoded callers.
	st, _ = post("application/json",
		`{"repo_id":`+id+`,"old":"`+old+`","new":"`+newSHA+`","ref":"refs/heads/main"}`)
	if st != http.StatusForbidden {
		t.Errorf("json protected push: status=%d, want 403", st)
	}
}
