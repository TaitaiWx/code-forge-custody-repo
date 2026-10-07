package mcp

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
)

type fixture struct {
	srv   *Server
	st    *store.Store
	git   *gitsvc.Service
	alice *store.User // owns alice/pub (public) and alice/priv (private)
	bob   *store.User // no grants
	admin *store.User
	pub   *store.Repo
	priv  *store.Repo
}

// seedDir holds a migrated DB + bare repos built once per package run.
// Migrations and argon2 hashing take seconds under -race, so every test
// copies this directory instead of rebuilding it.
var seedDir string

func TestMain(m *testing.M) {
	// Seeding hashes passwords; production argon2id params are slow under -race.
	store.UseFastPasswordHashingForTests()
	dir, err := os.MkdirTemp("", "forged-mcp-seed-")
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	if err := buildSeed(dir); err != nil {
		fmt.Fprintln(os.Stderr, "seed:", err)
		_ = os.RemoveAll(dir)
		os.Exit(1)
	}
	seedDir = dir
	code := m.Run()
	_ = os.RemoveAll(dir)
	os.Exit(code)
}

func buildSeed(dir string) error {
	ctx := context.Background()
	st, err := store.Open(filepath.Join(dir, "forged.db"))
	if err != nil {
		return err
	}
	defer st.Close()
	if err := st.Migrate(ctx); err != nil {
		return err
	}
	g := gitsvc.New(filepath.Join(dir, "repos"))
	var aliceID int64
	for _, u := range []struct {
		name  string
		admin bool
	}{{"alice", false}, {"bob", false}, {"root", true}} {
		id, err := st.CreateUser(ctx, u.name, u.name+"@example.com", "pw-"+u.name+"-123456", u.admin)
		if err != nil {
			return err
		}
		if u.name == "alice" {
			aliceID = id
		}
	}
	for _, r := range []struct {
		name, file, content string
		private             bool
	}{{"pub", "README.md", "hello public\n", false}, {"priv", "secret.txt", "top secret\n", true}} {
		if _, err := st.CreateRepo(ctx, aliceID, r.name, r.name+" repo", r.private); err != nil {
			return err
		}
		if err := g.Init("alice", r.name, "main"); err != nil {
			return err
		}
		if _, err := g.InitFirstCommit("alice", r.name, "main", r.file, r.content, "Alice", "alice@example.com", "init"); err != nil {
			return err
		}
	}
	return nil
}

func newFixture(t *testing.T) *fixture {
	t.Helper()
	ctx := context.Background()
	dir := t.TempDir()
	if err := os.CopyFS(dir, os.DirFS(seedDir)); err != nil {
		t.Fatal(err)
	}
	st, err := store.Open(filepath.Join(dir, "forged.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { st.Close() })
	g := gitsvc.New(filepath.Join(dir, "repos"))
	f := &fixture{st: st, git: g, srv: New(st, g)}

	user := func(name string) *store.User {
		u, err := st.GetUserByUsername(ctx, name)
		if err != nil {
			t.Fatal(err)
		}
		return u
	}
	repo := func(name string) *store.Repo {
		r, err := st.GetRepo(ctx, "alice", name)
		if err != nil {
			t.Fatal(err)
		}
		return r
	}
	f.alice, f.bob, f.admin = user("alice"), user("bob"), user("root")
	f.pub, f.priv = repo("pub"), repo("priv")
	return f
}

type rpcResp struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id"`
	Result  json.RawMessage `json:"result"`
	Error   *rpcError       `json:"error"`
}

func (f *fixture) raw(t *testing.T, viewer *store.User, body string) rpcResp {
	t.Helper()
	out, err := f.srv.Handle(context.Background(), viewer, []byte(body))
	if err != nil {
		t.Fatalf("Handle returned transport error: %v", err)
	}
	var r rpcResp
	if err := json.Unmarshal(out, &r); err != nil {
		t.Fatalf("response is not JSON: %v (%s)", err, out)
	}
	if r.JSONRPC != "2.0" {
		t.Fatalf("response jsonrpc = %q", r.JSONRPC)
	}
	return r
}

// call invokes tools/call and returns (text, error-object).
func (f *fixture) call(t *testing.T, viewer *store.User, tool string, args map[string]any) (string, *rpcError) {
	t.Helper()
	params, _ := json.Marshal(map[string]any{"name": tool, "arguments": args})
	r := f.raw(t, viewer, fmt.Sprintf(`{"jsonrpc":"2.0","id":7,"method":"tools/call","params":%s}`, params))
	if string(r.ID) != "7" {
		t.Fatalf("id not echoed: %s", r.ID)
	}
	if r.Error != nil {
		return "", r.Error
	}
	var res struct {
		Content []struct {
			Type string `json:"type"`
			Text string `json:"text"`
		} `json:"content"`
	}
	if err := json.Unmarshal(r.Result, &res); err != nil {
		t.Fatal(err)
	}
	if len(res.Content) != 1 || res.Content[0].Type != "text" {
		t.Fatalf("unexpected content shape: %s", r.Result)
	}
	return res.Content[0].Text, nil
}

// ok calls a tool and fails the test on any rpc error.
func (f *fixture) ok(t *testing.T, viewer *store.User, tool string, args map[string]any) string {
	t.Helper()
	text, e := f.call(t, viewer, tool, args)
	if e != nil {
		t.Fatalf("%s: unexpected rpc error %d: %s", tool, e.Code, e.Message)
	}
	return text
}

func mustErr(t *testing.T, e *rpcError, code int, sub string) {
	t.Helper()
	if e == nil {
		t.Fatalf("expected rpc error %d (%s), got success", code, sub)
	}
	if e.Code != code || !strings.Contains(e.Message, sub) {
		t.Fatalf("got error %d %q, want %d containing %q", e.Code, e.Message, code, sub)
	}
}

// ---------------- protocol ----------------

func TestInitialize(t *testing.T) {
	f := newFixture(t)
	r := f.raw(t, nil, `{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}`)
	if r.Error != nil {
		t.Fatalf("initialize failed: %+v", r.Error)
	}
	var res struct {
		ProtocolVersion string         `json:"protocolVersion"`
		Capabilities    map[string]any `json:"capabilities"`
		ServerInfo      struct {
			Name string `json:"name"`
		} `json:"serverInfo"`
	}
	if err := json.Unmarshal(r.Result, &res); err != nil {
		t.Fatal(err)
	}
	if res.ProtocolVersion == "" || res.ServerInfo.Name != "forged" {
		t.Fatalf("bad initialize result: %s", r.Result)
	}
	if _, ok := res.Capabilities["tools"]; !ok {
		t.Fatalf("tools capability missing: %s", r.Result)
	}
}

func TestIDEchoedVerbatim(t *testing.T) {
	f := newFixture(t)
	for _, id := range []string{`1`, `"abc"`, `null`} {
		r := f.raw(t, nil, `{"jsonrpc":"2.0","id":`+id+`,"method":"ping"}`)
		if string(r.ID) != id {
			t.Errorf("id %s echoed as %s", id, r.ID)
		}
		if r.Error != nil {
			t.Errorf("ping errored: %+v", r.Error)
		}
	}
}

func TestNotificationGetsNoResponse(t *testing.T) {
	f := newFixture(t)
	out, err := f.srv.Handle(context.Background(), nil, []byte(`{"jsonrpc":"2.0","method":"notifications/initialized"}`))
	if err != nil || out != nil {
		t.Fatalf("notification produced response %q err=%v", out, err)
	}
}

func TestToolsList(t *testing.T) {
	f := newFixture(t)
	r := f.raw(t, nil, `{"jsonrpc":"2.0","id":2,"method":"tools/list"}`)
	var res struct {
		Tools []Tool `json:"tools"`
	}
	if err := json.Unmarshal(r.Result, &res); err != nil {
		t.Fatal(err)
	}
	want := []string{"list_repos", "list_files", "read_file", "search_code", "list_prs",
		"list_issues", "create_issue", "comment_issue", "open_pr", "comment_pr"}
	if len(res.Tools) != len(want) {
		t.Fatalf("got %d tools, want %d", len(res.Tools), len(want))
	}
	for i, tool := range res.Tools {
		if tool.Name != want[i] {
			t.Errorf("tool[%d] = %s, want %s", i, tool.Name, want[i])
		}
		if tool.Description == "" || tool.InputSchema["type"] != "object" {
			t.Errorf("tool %s has incomplete descriptor", tool.Name)
		}
	}
}

func TestProtocolErrors(t *testing.T) {
	f := newFixture(t)
	cases := []struct {
		name, body string
		code       int
	}{
		{"malformed json", `{"jsonrpc":"2.0","id":1,"method":`, -32700},
		{"not an object", `[1,2,3]`, -32700},
		{"empty body", ``, -32700},
		{"wrong version", `{"jsonrpc":"1.0","id":1,"method":"tools/list"}`, -32600},
		{"missing version", `{"id":1,"method":"tools/list"}`, -32600},
		{"unknown method", `{"jsonrpc":"2.0","id":1,"method":"resources/list"}`, -32601},
		{"tools/call without params", `{"jsonrpc":"2.0","id":1,"method":"tools/call"}`, -32602},
		{"tools/call params wrong type", `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":[1]}`, -32602},
		{"unknown tool", `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"rm_rf","arguments":{}}}`, -32602},
		{"arguments wrong type", `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"read_file","arguments":"x"}}`, -32602},
		{"number as string", `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"comment_issue","arguments":{"owner":"alice","name":"pub","number":"1","body":"b"}}}`, -32602},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			r := f.raw(t, f.alice, tc.body)
			if r.Error == nil || r.Error.Code != tc.code {
				t.Fatalf("got %+v, want code %d", r.Error, tc.code)
			}
			if r.Result != nil {
				t.Fatalf("error response must not carry result: %s", r.Result)
			}
		})
	}
	// Parse errors can't know the id; spec says it must be null.
	r := f.raw(t, nil, `{bad`)
	if string(r.ID) != "null" {
		t.Fatalf("parse error id = %s, want null", r.ID)
	}
}

// ---------------- read tools ----------------

func TestReadTools_HappyPath(t *testing.T) {
	f := newFixture(t)

	out := f.ok(t, f.alice, "list_repos", nil)
	if !strings.Contains(out, "alice/pub") || !strings.Contains(out, "alice/priv") {
		t.Fatalf("owner should see both repos: %q", out)
	}

	out = f.ok(t, f.alice, "list_files", map[string]any{"owner": "alice", "name": "pub"})
	if !strings.Contains(out, "f  README.md") {
		t.Fatalf("list_files: %q", out)
	}

	out = f.ok(t, f.alice, "read_file", map[string]any{"owner": "alice", "name": "pub", "path": "README.md"})
	if out != "hello public\n" {
		t.Fatalf("read_file: %q", out)
	}

	_, e := f.call(t, f.alice, "read_file", map[string]any{"owner": "alice", "name": "pub", "path": "nope.md"})
	mustErr(t, e, -32000, "")

	if err := f.st.IndexFile(context.Background(), f.pub.ID, "main", "README.md", "needle in haystack"); err != nil {
		t.Fatal(err)
	}
	out = f.ok(t, nil, "search_code", map[string]any{"query": "needle"})
	if !strings.Contains(out, "alice/pub @ README.md") {
		t.Fatalf("search_code: %q", out)
	}
	out = f.ok(t, nil, "search_code", map[string]any{"query": "zzzznotfound"})
	if out != "(no matches)" {
		t.Fatalf("empty search: %q", out)
	}

	out = f.ok(t, f.alice, "list_prs", map[string]any{"owner": "alice", "name": "pub"})
	if out != "(none)" {
		t.Fatalf("list_prs empty: %q", out)
	}
	out = f.ok(t, f.alice, "list_issues", map[string]any{"owner": "alice", "name": "pub", "state": "all"})
	if out != "(none)" {
		t.Fatalf("list_issues empty: %q", out)
	}
}

func TestReadFile_TruncatesLargeFiles(t *testing.T) {
	f := newFixture(t)
	big := strings.Repeat("x", 70*1024)
	if _, err := f.git.FileEdit("alice", "pub", "main", "big.txt", big, "A", "a@x", "big"); err != nil {
		t.Fatal(err)
	}
	out := f.ok(t, f.alice, "read_file", map[string]any{"owner": "alice", "name": "pub", "path": "big.txt"})
	if !strings.HasPrefix(out, strings.Repeat("x", 64*1024)) || !strings.Contains(out, "truncated") || len(out) > 65*1024 {
		t.Fatalf("not truncated properly: len=%d", len(out))
	}
}

// ---------------- authorization ----------------

func TestPrivateRepoAccessControl(t *testing.T) {
	f := newFixture(t)
	args := map[string]any{"owner": "alice", "name": "priv", "path": "secret.txt"}

	for name, viewer := range map[string]*store.User{"anonymous": nil, "bob": f.bob} {
		t.Run(name, func(t *testing.T) {
			for _, tool := range []string{"read_file", "list_files", "list_prs", "list_issues"} {
				_, e := f.call(t, viewer, tool, args)
				mustErr(t, e, -32000, "forbidden")
			}
			out := f.ok(t, viewer, "list_repos", nil)
			if strings.Contains(out, "priv") {
				t.Fatalf("private repo leaked in list_repos: %q", out)
			}
			if !strings.Contains(out, "alice/pub") {
				t.Fatalf("public repo missing: %q", out)
			}
		})
	}

	// Admin and owner can read.
	for _, viewer := range []*store.User{f.alice, f.admin} {
		out := f.ok(t, viewer, "read_file", args)
		if out != "top secret\n" {
			t.Fatalf("%s read_file: %q", viewer.Username, out)
		}
	}

	// A read collaborator gains access.
	if err := f.st.AddCollaborator(context.Background(), f.priv.ID, f.bob.ID, "read"); err != nil {
		t.Fatal(err)
	}
	f.ok(t, f.bob, "read_file", args)

	// Private content must not show up via search either.
	if err := f.st.IndexFile(context.Background(), f.priv.ID, "main", "secret.txt", "classified payload"); err != nil {
		t.Fatal(err)
	}
	out := f.ok(t, nil, "search_code", map[string]any{"query": "classified"})
	if out != "(no matches)" {
		t.Fatalf("anonymous search leaked private file: %q", out)
	}
}

func TestUnknownRepo(t *testing.T) {
	f := newFixture(t)
	_, e := f.call(t, f.admin, "list_files", map[string]any{"owner": "alice", "name": "ghost"})
	mustErr(t, e, -32000, "repo not found")
	_, e = f.call(t, f.admin, "read_file", map[string]any{"owner": "../alice", "name": "pub", "path": "README.md"})
	mustErr(t, e, -32000, "repo not found")
}

func TestSoftDeletedRepoHidden(t *testing.T) {
	f := newFixture(t)
	ctx := context.Background()
	if err := f.st.SoftDeleteRepo(ctx, f.pub.ID); err != nil {
		t.Fatal(err)
	}
	_, e := f.call(t, f.alice, "read_file", map[string]any{"owner": "alice", "name": "pub", "path": "README.md"})
	mustErr(t, e, -32000, "repo not found")
	_, e = f.call(t, f.alice, "create_issue", map[string]any{"owner": "alice", "name": "pub", "title": "x"})
	mustErr(t, e, -32000, "repo not found")
	out := f.ok(t, f.alice, "list_repos", nil)
	if strings.Contains(out, "alice/pub") {
		t.Fatalf("trashed repo listed: %q", out)
	}
}

func TestWriteToolsRequireAuth(t *testing.T) {
	f := newFixture(t)
	calls := map[string]map[string]any{
		"create_issue":  {"owner": "alice", "name": "pub", "title": "t"},
		"comment_issue": {"owner": "alice", "name": "pub", "number": 1, "body": "b"},
		"open_pr":       {"owner": "alice", "name": "pub", "title": "t", "source_branch": "feature", "target_branch": "main"},
		"comment_pr":    {"owner": "alice", "name": "pub", "number": 1, "body": "b"},
	}
	for tool, args := range calls {
		_, e := f.call(t, nil, tool, args)
		mustErr(t, e, -32000, "authentication required")
	}
	issues, _ := f.st.ListIssues(context.Background(), f.pub.ID, "all")
	prs, _ := f.st.ListPRs(context.Background(), f.pub.ID, "all")
	if len(issues) != 0 || len(prs) != 0 {
		t.Fatalf("anonymous write side-effects: %d issues, %d prs", len(issues), len(prs))
	}
}

func TestWriteToolsOnPrivateRepoForbiddenForOutsider(t *testing.T) {
	f := newFixture(t)
	_, e := f.call(t, f.bob, "create_issue", map[string]any{"owner": "alice", "name": "priv", "title": "spam"})
	mustErr(t, e, -32000, "forbidden")
	issues, _ := f.st.ListIssues(context.Background(), f.priv.ID, "all")
	if len(issues) != 0 {
		t.Fatalf("issue created on private repo by outsider")
	}
}

// ---------------- write tools happy path ----------------

func TestIssueLifecycle(t *testing.T) {
	f := newFixture(t)
	out := f.ok(t, f.bob, "create_issue", map[string]any{"owner": "alice", "name": "pub", "title": "Bug", "description": "d"})
	if out != "Opened #1: Bug" {
		t.Fatalf("create_issue: %q", out)
	}
	_, e := f.call(t, f.bob, "create_issue", map[string]any{"owner": "alice", "name": "pub", "title": ""})
	mustErr(t, e, -32000, "title required")

	out = f.ok(t, f.alice, "comment_issue", map[string]any{"owner": "alice", "name": "pub", "number": 1, "body": "ack"})
	if !strings.HasPrefix(out, "Comment posted on issue #1") {
		t.Fatalf("comment_issue: %q", out)
	}
	_, e = f.call(t, f.alice, "comment_issue", map[string]any{"owner": "alice", "name": "pub", "number": 99, "body": "x"})
	mustErr(t, e, -32000, "issue not found")

	out = f.ok(t, f.alice, "list_issues", map[string]any{"owner": "alice", "name": "pub"})
	if !strings.Contains(out, "#1 [open] Bug — by bob") {
		t.Fatalf("list_issues: %q", out)
	}
	cs, err := f.st.ListIssueComments(context.Background(), mustIssueID(t, f, 1))
	if err != nil || len(cs) != 1 || cs[0].Body != "ack" {
		t.Fatalf("comment not persisted: %v %+v", err, cs)
	}
}

func mustIssueID(t *testing.T, f *fixture, n int) int64 {
	t.Helper()
	is, err := f.st.GetIssue(context.Background(), f.pub.ID, n)
	if err != nil {
		t.Fatal(err)
	}
	return is.ID
}

func TestPRLifecycle(t *testing.T) {
	f := newFixture(t)
	gitBin, err := exec.LookPath("git")
	if err != nil {
		t.Skip("git not installed")
	}
	if out, err := exec.Command(gitBin, "--git-dir", f.git.Path("alice", "pub"), "branch", "feature", "main").CombinedOutput(); err != nil {
		t.Fatalf("git branch: %v %s", err, out)
	}
	if _, err := f.git.FileEdit("alice", "pub", "feature", "new.txt", "new\n", "A", "a@x", "feat"); err != nil {
		t.Fatal(err)
	}

	// Non-existent branch is rejected instead of creating a dangling PR.
	_, e := f.call(t, f.alice, "open_pr", map[string]any{
		"owner": "alice", "name": "pub", "title": "Ghost", "source_branch": "does-not-exist", "target_branch": "main",
	})
	mustErr(t, e, -32000, "branch error")
	if prs, _ := f.st.ListPRs(context.Background(), f.pub.ID, "all"); len(prs) != 0 {
		t.Fatalf("dangling PR created: %d", len(prs))
	}

	out := f.ok(t, f.alice, "open_pr", map[string]any{
		"owner": "alice", "name": "pub", "title": "Feature", "source_branch": "feature", "target_branch": "main",
	})
	if out != "Opened PR #1: Feature (feature → main)" {
		t.Fatalf("open_pr: %q", out)
	}
	out = f.ok(t, f.bob, "comment_pr", map[string]any{"owner": "alice", "name": "pub", "number": 1, "body": "lgtm"})
	if !strings.HasPrefix(out, "Comment posted on PR #1") {
		t.Fatalf("comment_pr: %q", out)
	}
	_, e = f.call(t, f.bob, "comment_pr", map[string]any{"owner": "alice", "name": "pub", "number": 5, "body": "x"})
	mustErr(t, e, -32000, "PR not found")

	out = f.ok(t, nil, "list_prs", map[string]any{"owner": "alice", "name": "pub"})
	if !strings.Contains(out, "#1 [open] Feature — feature → main by alice") {
		t.Fatalf("list_prs: %q", out)
	}
}
