package ssh

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"encoding/pem"
	"errors"
	"fmt"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"

	xssh "golang.org/x/crypto/ssh"
)

// Users seeded once per package run (see TestMain):
//
//	alice — owns alice/pub (public) and alice/priv (private)
//	bob   — write collaborator on alice/priv
//	carol — read collaborator on alice/priv
//	dave  — no grants
//	eve   — has a key pair but it is NOT registered
var seedUsers = []string{"alice", "bob", "carol", "dave"}

var seedDir string

func TestMain(m *testing.M) {
	// Seeding hashes passwords; production argon2id params are slow under -race.
	store.UseFastPasswordHashingForTests()
	dir, err := os.MkdirTemp("", "forged-ssh-seed-")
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

// buildSeed migrates a DB and creates users/keys/repos once; migrations and
// argon2 hashing take seconds under -race, so tests copy the result.
func buildSeed(dir string) error {
	ctx := context.Background()
	data := filepath.Join(dir, "data")
	keys := filepath.Join(dir, "keys")
	for _, d := range []string{data, keys} {
		if err := os.MkdirAll(d, 0o700); err != nil {
			return err
		}
	}
	st, err := store.Open(filepath.Join(data, "forged.db"))
	if err != nil {
		return err
	}
	defer st.Close()
	if err := st.Migrate(ctx); err != nil {
		return err
	}
	ids := map[string]int64{}
	for _, u := range append(seedUsers, "eve") {
		pub, err := writeKeyPair(filepath.Join(keys, u))
		if err != nil {
			return err
		}
		if u == "eve" {
			continue // unregistered key
		}
		id, err := st.CreateUser(ctx, u, u+"@example.com", "pw-"+u+"-123456", false)
		if err != nil {
			return err
		}
		ids[u] = id
		if _, err := st.AddSSHKey(ctx, id, u+"-laptop", pub); err != nil {
			return err
		}
	}
	g := gitsvc.New(filepath.Join(data, "repos"))
	for _, r := range []struct {
		name    string
		private bool
	}{{"pub", false}, {"priv", true}} {
		if _, err := st.CreateRepo(ctx, ids["alice"], r.name, "", r.private); err != nil {
			return err
		}
		if err := g.Init("alice", r.name, "main"); err != nil {
			return err
		}
		if _, err := g.InitFirstCommit("alice", r.name, "main", "README.md", r.name+" readme\n", "Alice", "alice@example.com", "init"); err != nil {
			return err
		}
	}
	priv, err := st.GetRepo(ctx, "alice", "priv")
	if err != nil {
		return err
	}
	if err := st.AddCollaborator(ctx, priv.ID, ids["bob"], "write"); err != nil {
		return err
	}
	return st.AddCollaborator(ctx, priv.ID, ids["carol"], "read")
}

// writeKeyPair stores an OpenSSH private key at path (0600, usable by the
// ssh CLI) and returns the authorized_keys line.
func writeKeyPair(path string) (string, error) {
	pub, priv, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		return "", err
	}
	block, err := xssh.MarshalPrivateKey(priv, "")
	if err != nil {
		return "", err
	}
	if err := os.WriteFile(path, pem.EncodeToMemory(block), 0o600); err != nil {
		return "", err
	}
	sp, err := xssh.NewPublicKey(pub)
	if err != nil {
		return "", err
	}
	return string(xssh.MarshalAuthorizedKey(sp)), nil
}

type pushEvent struct {
	repo          string
	before, after map[string]string
	pusher        string
}

type env struct {
	addr   string
	st     *store.Store
	git    *gitsvc.Service
	data   string
	pushes chan pushEvent
}

func startServer(t *testing.T) *env {
	t.Helper()
	data := t.TempDir()
	if err := os.CopyFS(data, os.DirFS(filepath.Join(seedDir, "data"))); err != nil {
		t.Fatal(err)
	}
	st, err := store.Open(filepath.Join(data, "forged.db"))
	if err != nil {
		t.Fatal(err)
	}
	e := &env{st: st, git: gitsvc.New(filepath.Join(data, "repos")), data: data, pushes: make(chan pushEvent, 8)}
	srv, err := New(Deps{
		Addr:     "127.0.0.1:0",
		HostKey:  filepath.Join(data, "ssh_host_ed25519"),
		Store:    st,
		ReposDir: filepath.Join(data, "repos"),
		OnPush: func(repo *store.Repo, before, after map[string]string, pusher string) {
			e.pushes <- pushEvent{repo.OwnerUsername + "/" + repo.Name, before, after, pusher}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	e.addr = ln.Addr().String()
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = srv.Serve(ln)
	}()
	t.Cleanup(func() {
		_ = srv.Close()
		<-done
		_ = st.Close()
	})
	return e
}

func signerFor(t *testing.T, user string) xssh.Signer {
	t.Helper()
	data, err := os.ReadFile(filepath.Join(seedDir, "keys", user))
	if err != nil {
		t.Fatal(err)
	}
	s, err := xssh.ParsePrivateKey(data)
	if err != nil {
		t.Fatal(err)
	}
	return s
}

func (e *env) dial(t *testing.T, user string) (*xssh.Client, error) {
	t.Helper()
	return xssh.Dial("tcp", e.addr, &xssh.ClientConfig{
		User:            "git",
		Auth:            []xssh.AuthMethod{xssh.PublicKeys(signerFor(t, user))},
		HostKeyCallback: xssh.InsecureIgnoreHostKey(),
		Timeout:         10 * time.Second,
	})
}

type result struct {
	stdout, stderr string
	exit           int
}

// run executes one command over a fresh SSH session. stdin is written then
// closed, which for git-*-pack amounts to "flush, nothing to do".
func (e *env) run(t *testing.T, user, command string, stdin string, envs map[string]string) result {
	t.Helper()
	c, err := e.dial(t, user)
	if err != nil {
		t.Fatalf("dial as %s: %v", user, err)
	}
	defer c.Close()
	sess, err := c.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer sess.Close()
	for k, v := range envs {
		_ = sess.Setenv(k, v)
	}
	var out, errb bytes.Buffer
	sess.Stdout, sess.Stderr = &out, &errb
	sess.Stdin = strings.NewReader(stdin)
	code := 0
	if command == "" {
		if err := sess.Shell(); err != nil {
			t.Fatal(err)
		}
		err = sess.Wait()
	} else {
		err = sess.Run(command)
	}
	if err != nil {
		var ee *xssh.ExitError
		if !errors.As(err, &ee) {
			t.Fatalf("run %q: %v", command, err)
		}
		code = ee.ExitStatus()
	}
	return result{out.String(), errb.String(), code}
}

const flushPkt = "0000"

// ---------------- authentication ----------------

func TestAuth_RegisteredKeyAccepted(t *testing.T) {
	e := startServer(t)
	c, err := e.dial(t, "alice")
	if err != nil {
		t.Fatalf("registered key rejected: %v", err)
	}
	_ = c.Close()
}

func TestAuth_UnknownKeyRejected(t *testing.T) {
	e := startServer(t)
	_, err := e.dial(t, "eve")
	if err == nil || !strings.Contains(err.Error(), "unable to authenticate") {
		t.Fatalf("unknown key must fail the handshake, got %v", err)
	}
}

// A soft-deleted (trashed) user's registered key must stop authenticating,
// and work again once the account is restored.
func TestAuth_SoftDeletedUserKeyRejected(t *testing.T) {
	e := startServer(t)
	ctx := context.Background()
	dave, err := e.st.GetUserByUsername(ctx, "dave")
	if err != nil {
		t.Fatal(err)
	}
	if err := e.st.SoftDeleteUser(ctx, dave.ID); err != nil {
		t.Fatal(err)
	}
	if c, err := e.dial(t, "dave"); err == nil {
		_ = c.Close()
		t.Fatal("soft-deleted user's SSH key still authenticates")
	}
	if err := e.st.RestoreUser(ctx, dave.ID); err != nil {
		t.Fatal(err)
	}
	c, err := e.dial(t, "dave")
	if err != nil {
		t.Fatalf("restored user's SSH key rejected: %v", err)
	}
	_ = c.Close()
}

func TestAuth_PasswordAndNoneRejected(t *testing.T) {
	e := startServer(t)
	for name, m := range map[string]xssh.AuthMethod{
		"password": xssh.Password("pw-alice-123456"),
		"keyboard": xssh.KeyboardInteractive(func(string, string, []string, []bool) ([]string, error) { return nil, nil }),
	} {
		_, err := xssh.Dial("tcp", e.addr, &xssh.ClientConfig{
			User: "alice", Auth: []xssh.AuthMethod{m},
			HostKeyCallback: xssh.InsecureIgnoreHostKey(), Timeout: 10 * time.Second,
		})
		if err == nil {
			t.Fatalf("%s auth must not be accepted", name)
		}
	}
}

func TestHostKeyPersistedAndStable(t *testing.T) {
	e := startServer(t)
	var seen []string
	for i := 0; i < 2; i++ {
		c, err := xssh.Dial("tcp", e.addr, &xssh.ClientConfig{
			User: "git", Auth: []xssh.AuthMethod{xssh.PublicKeys(signerFor(t, "alice"))},
			HostKeyCallback: func(_ string, _ net.Addr, k xssh.PublicKey) error {
				seen = append(seen, xssh.FingerprintSHA256(k))
				return nil
			},
		})
		if err != nil {
			t.Fatal(err)
		}
		_ = c.Close()
	}
	fp, authorized, err := HostFingerprint(filepath.Join(e.data, "ssh_host_ed25519"))
	if err != nil {
		t.Fatal(err)
	}
	if seen[0] != fp || seen[1] != fp {
		t.Fatalf("host key mismatch: served %v, on disk %s", seen, fp)
	}
	if !strings.HasPrefix(authorized, "ssh-ed25519 ") {
		t.Fatalf("authorized line: %q", authorized)
	}
	fi, _ := os.Stat(filepath.Join(e.data, "ssh_host_ed25519"))
	if fi.Mode().Perm() != 0o600 {
		t.Fatalf("host key mode %v", fi.Mode().Perm())
	}
}

func TestHostFingerprint_Errors(t *testing.T) {
	if _, _, err := HostFingerprint(filepath.Join(t.TempDir(), "missing")); err == nil {
		t.Fatal("expected error for missing file")
	}
	bad := filepath.Join(t.TempDir(), "bad")
	_ = os.WriteFile(bad, []byte("not a key"), 0o600)
	if _, _, err := HostFingerprint(bad); err == nil {
		t.Fatal("expected error for garbage key")
	}
}

func TestNew_HostKeyDirNotWritable(t *testing.T) {
	f := filepath.Join(t.TempDir(), "file")
	_ = os.WriteFile(f, nil, 0o600)
	if _, err := New(Deps{HostKey: filepath.Join(f, "sub", "key")}); err == nil {
		t.Fatal("expected host key error")
	}
}

// ---------------- protocol-level permission checks ----------------

func TestUploadPack_Permissions(t *testing.T) {
	e := startServer(t)
	cases := []struct {
		user, repo string
		ok         bool
		errSub     string
	}{
		{"dave", "alice/pub", true, ""},
		{"alice", "alice/priv", true, ""},
		{"bob", "alice/priv", true, ""},
		{"carol", "alice/priv", true, ""},
		{"dave", "alice/priv", false, "forbidden"},
		{"dave", "alice/ghost", false, "repo not found"},
	}
	for _, tc := range cases {
		t.Run(tc.user+"->"+tc.repo, func(t *testing.T) {
			r := e.run(t, tc.user, "git-upload-pack '/"+tc.repo+".git'", flushPkt, nil)
			if tc.ok {
				if r.exit != 0 || !strings.Contains(r.stdout, "refs/heads/main") {
					t.Fatalf("expected ref advertisement, got exit=%d out=%q err=%q", r.exit, r.stdout, r.stderr)
				}
				return
			}
			if r.exit == 0 || !strings.Contains(r.stderr, tc.errSub) {
				t.Fatalf("expected %q failure, got exit=%d err=%q", tc.errSub, r.exit, r.stderr)
			}
			if strings.Contains(r.stdout, "refs/heads") {
				t.Fatalf("refs leaked on denial: %q", r.stdout)
			}
		})
	}
}

func TestReceivePack_Permissions(t *testing.T) {
	e := startServer(t)
	cases := []struct {
		user, repo string
		ok         bool
	}{
		{"alice", "alice/priv", true},
		{"bob", "alice/priv", true},
		{"carol", "alice/priv", false}, // read-only collaborator
		{"dave", "alice/priv", false},  // no access
		{"dave", "alice/pub", false},   // public read != write
	}
	for _, tc := range cases {
		t.Run(tc.user+"->"+tc.repo, func(t *testing.T) {
			r := e.run(t, tc.user, "git-receive-pack '/"+tc.repo+".git'", flushPkt, nil)
			if tc.ok {
				if r.exit != 0 || !strings.Contains(r.stdout, "report-status") {
					t.Fatalf("expected receive-pack advertisement, got exit=%d out=%q err=%q", r.exit, r.stdout, r.stderr)
				}
				return
			}
			if r.exit == 0 || !strings.Contains(r.stderr, "forbidden") {
				t.Fatalf("expected forbidden, got exit=%d err=%q", r.exit, r.stderr)
			}
			if r.stdout != "" {
				t.Fatalf("receive-pack started for unauthorized user: %q", r.stdout)
			}
		})
	}
}

func TestRepoPathForms(t *testing.T) {
	e := startServer(t)
	for _, p := range []string{"/alice/pub.git", "alice/pub.git", "/alice/pub", "'alice/pub'", `"/alice/pub.git"`} {
		r := e.run(t, "dave", "git-upload-pack "+p, flushPkt, nil)
		if r.exit != 0 || !strings.Contains(r.stdout, "refs/heads/main") {
			t.Errorf("path form %s rejected: exit=%d err=%q", p, r.exit, r.stderr)
		}
	}
}

func TestRejectsNonGitAndMaliciousCommands(t *testing.T) {
	e := startServer(t)
	marker := filepath.Join(t.TempDir(), "pwned")
	cases := []struct {
		name, cmd, errSub string
	}{
		{"interactive shell", "", "git-only"},
		{"single word", "git-upload-pack", "git-only"},
		{"plain shell command", "ls -la /", "unsupported command"},
		{"sh -c", "sh -c 'touch " + marker + "'", "unsupported command"},
		{"git with space", "git upload-pack '/alice/pub.git'", "unsupported command"},
		{"upload-archive", "git-upload-archive '/alice/pub.git'", "unsupported command"},
		{"scp", "scp -t /tmp", "unsupported command"},
		{"traversal deep", "git-upload-pack '../../etc'", "invalid repo path"},
		{"traversal abs", "git-upload-pack '/etc/passwd/../../x/y/z'", "invalid repo path"},
		{"traversal two segments", "git-upload-pack '../etc'", "invalid repo path"},
		{"traversal into owner dir", "git-receive-pack '/alice/../alice/priv.git'", "invalid repo path"},
		{"dot owner", "git-upload-pack './pub.git'", "invalid repo path"},
		{"empty segments", "git-upload-pack '//pub.git'", "invalid repo path"},
		{"semicolon", "git-upload-pack '/alice/pub.git; touch " + marker + "'", ""},
		{"semicolon unquoted", "git-upload-pack /alice/pub.git; touch " + marker, ""},
		{"subshell", "git-upload-pack '$(touch " + marker + ")/pub.git'", ""},
		{"backticks", "git-upload-pack '/alice/`touch " + marker + "`.git'", ""},
		{"option injection", "git-upload-pack '--help'", "invalid repo path"},
		{"option as owner", "git-upload-pack '--upload-pack=touch/x'", "repo not found"},
		{"newline", "git-upload-pack '/alice/pub.git\ntouch " + marker + "'", ""},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			r := e.run(t, "alice", tc.cmd, flushPkt, nil)
			if r.exit == 0 {
				t.Fatalf("command %q accepted (out=%q)", tc.cmd, r.stdout)
			}
			if tc.errSub == "" {
				// Shell metacharacters must land in path validation / lookup.
				if !strings.Contains(r.stderr, "invalid repo path") && !strings.Contains(r.stderr, "repo not found") {
					t.Fatalf("command %q: unexpected stderr %q", tc.cmd, r.stderr)
				}
			} else if !strings.Contains(r.stderr, tc.errSub) {
				t.Fatalf("command %q: stderr %q does not contain %q", tc.cmd, r.stderr, tc.errSub)
			}
			if strings.Contains(r.stdout, "refs/heads") {
				t.Fatalf("command %q leaked refs", tc.cmd)
			}
		})
	}
	if _, err := os.Stat(marker); err == nil {
		t.Fatal("command injection executed")
	}
}

// Client-sent env vars must never reach git: GIT_TRACE would dump internals to
// stderr, GIT_DIR / GIT_CONFIG_* could redirect the process to another repo.
func TestClientEnvIgnored(t *testing.T) {
	e := startServer(t)
	r := e.run(t, "dave", "git-upload-pack '/alice/pub.git'", flushPkt, map[string]string{
		"GIT_TRACE":          "1",
		"GIT_DIR":            filepath.Join(e.data, "repos", "alice", "priv.git"),
		"GIT_CONFIG_COUNT":   "1",
		"GIT_CONFIG_KEY_0":   "uploadpack.packObjectsHook",
		"GIT_CONFIG_VALUE_0": "touch /tmp/forged-pwned",
	})
	if r.exit != 0 {
		t.Fatalf("upload-pack failed: %q", r.stderr)
	}
	if strings.Contains(r.stderr, "trace") {
		t.Fatalf("GIT_TRACE honored: %q", r.stderr)
	}
	pubHead, _ := e.git.Snapshot("alice", "pub")
	if !strings.Contains(r.stdout, pubHead["refs/heads/main"]) {
		t.Fatalf("advertisement is not for alice/pub (GIT_DIR honored?)")
	}
}

func TestSoftDeletedRepoNotServed(t *testing.T) {
	e := startServer(t)
	repo, err := e.st.GetRepo(context.Background(), "alice", "pub")
	if err != nil {
		t.Fatal(err)
	}
	if err := e.st.SoftDeleteRepo(context.Background(), repo.ID); err != nil {
		t.Fatal(err)
	}
	for _, verb := range []string{"git-upload-pack", "git-receive-pack"} {
		r := e.run(t, "alice", verb+" '/alice/pub.git'", flushPkt, nil)
		if r.exit == 0 || !strings.Contains(r.stderr, "repo not found") {
			t.Fatalf("%s on trashed repo: exit=%d err=%q", verb, r.exit, r.stderr)
		}
	}
}

func TestArchivedRepoReadOnly(t *testing.T) {
	e := startServer(t)
	repo, _ := e.st.GetRepo(context.Background(), "alice", "priv")
	if err := e.st.SetArchived(context.Background(), repo.ID, true); err != nil {
		t.Fatal(err)
	}
	r := e.run(t, "bob", "git-receive-pack '/alice/priv.git'", flushPkt, nil)
	if r.exit == 0 || !strings.Contains(r.stderr, "archived") {
		t.Fatalf("push to archived repo: exit=%d err=%q", r.exit, r.stderr)
	}
	r = e.run(t, "bob", "git-upload-pack '/alice/priv.git'", flushPkt, nil)
	if r.exit != 0 {
		t.Fatalf("clone of archived repo should work: %q", r.stderr)
	}
}

func TestParseRepoPath(t *testing.T) {
	cases := map[string][2]string{
		"/a/b.git":   {"a", "b"},
		"a/b":        {"a", "b"},
		"/a/b":       {"a", "b"},
		"/a/b/c.git": {"a/b", "c"},
	}
	for in, want := range cases {
		o, n, ok := parseRepoPath(in)
		if !ok || o != want[0] || n != want[1] {
			t.Errorf("parseRepoPath(%q) = %q %q %v", in, o, n, ok)
		}
	}
	for _, in := range []string{"", "/", "a", "/a/", "//b", "a//b", "../../etc", "a/../b"} {
		if _, _, ok := parseRepoPath(in); ok {
			t.Errorf("parseRepoPath(%q) accepted", in)
		}
	}
}

// ---------------- end-to-end with the real git client ----------------

type gitClient struct {
	t    *testing.T
	git  string
	env  []string
	addr string
}

func newGitClient(t *testing.T, e *env, user string) *gitClient {
	t.Helper()
	gitBin, err := exec.LookPath("git")
	if err != nil {
		t.Skip("git not installed")
	}
	sshBin, err := exec.LookPath("ssh")
	if err != nil {
		t.Skip("ssh client not installed")
	}
	_, port, _ := net.SplitHostPort(e.addr)
	key := filepath.Join(seedDir, "keys", user)
	sshCmd := fmt.Sprintf("%s -F /dev/null -p %s -i %s -o IdentitiesOnly=yes -o IdentityAgent=none "+
		"-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o BatchMode=yes",
		sshBin, port, key)
	home := t.TempDir()
	return &gitClient{
		t: t, git: gitBin, addr: e.addr,
		env: append(os.Environ(),
			"HOME="+home,
			"GIT_CONFIG_NOSYSTEM=1",
			"GIT_CONFIG_GLOBAL=/dev/null",
			"GIT_SSH_COMMAND="+sshCmd,
			"GIT_TERMINAL_PROMPT=0",
			"GIT_AUTHOR_NAME="+user, "GIT_AUTHOR_EMAIL="+user+"@example.com",
			"GIT_COMMITTER_NAME="+user, "GIT_COMMITTER_EMAIL="+user+"@example.com",
		),
	}
}

func (g *gitClient) url(repo string) string {
	return "ssh://git@" + g.addr + "/" + repo + ".git"
}

func (g *gitClient) run(dir string, args ...string) (string, error) {
	g.t.Helper()
	cmd := exec.Command(g.git, args...)
	cmd.Dir = dir
	cmd.Env = g.env
	out, err := cmd.CombinedOutput()
	return string(out), err
}

func (g *gitClient) mustRun(dir string, args ...string) string {
	g.t.Helper()
	out, err := g.run(dir, args...)
	if err != nil {
		g.t.Fatalf("git %v: %v\n%s", args, err, out)
	}
	return out
}

func TestGitE2E_CloneAndPush(t *testing.T) {
	e := startServer(t)
	work := t.TempDir()

	// Anyone authenticated can clone a public repo.
	dave := newGitClient(t, e, "dave")
	dave.mustRun(work, "clone", dave.url("alice/pub"), "pub-dave")
	readme, err := os.ReadFile(filepath.Join(work, "pub-dave", "README.md"))
	if err != nil || string(readme) != "pub readme\n" {
		t.Fatalf("cloned content: %q %v", readme, err)
	}

	// No-access user cannot clone a private repo.
	out, err := dave.run(work, "clone", dave.url("alice/priv"), "priv-dave")
	if err == nil || !strings.Contains(out, "forbidden") {
		t.Fatalf("dave cloned private repo: %v\n%s", err, out)
	}

	// Writer clones, commits and pushes.
	bob := newGitClient(t, e, "bob")
	bob.mustRun(work, "clone", bob.url("alice/priv"), "priv-bob")
	repoDir := filepath.Join(work, "priv-bob")
	if err := os.WriteFile(filepath.Join(repoDir, "bob.txt"), []byte("from bob\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	bob.mustRun(repoDir, "add", "bob.txt")
	bob.mustRun(repoDir, "commit", "-m", "bob change")
	before, _ := e.git.Snapshot("alice", "priv")
	bob.mustRun(repoDir, "push", "origin", "main")
	newHead := strings.TrimSpace(bob.mustRun(repoDir, "rev-parse", "HEAD"))

	after, _ := e.git.Snapshot("alice", "priv")
	if after["refs/heads/main"] != newHead {
		t.Fatalf("server main = %s, want %s", after["refs/heads/main"], newHead)
	}
	select {
	case ev := <-e.pushes:
		if ev.repo != "alice/priv" || ev.pusher != "bob" {
			t.Fatalf("push hook event: %+v", ev)
		}
		if ev.before["refs/heads/main"] != before["refs/heads/main"] || ev.after["refs/heads/main"] != newHead {
			t.Fatalf("push hook snapshots wrong: before=%v after=%v", ev.before, ev.after)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("OnPush not invoked")
	}

	// Read-only collaborator can clone but not push.
	carol := newGitClient(t, e, "carol")
	carol.mustRun(work, "clone", carol.url("alice/priv"), "priv-carol")
	carolDir := filepath.Join(work, "priv-carol")
	if _, err := os.Stat(filepath.Join(carolDir, "bob.txt")); err != nil {
		t.Fatalf("carol's clone misses bob's commit: %v", err)
	}
	_ = os.WriteFile(filepath.Join(carolDir, "carol.txt"), []byte("x\n"), 0o644)
	carol.mustRun(carolDir, "add", "carol.txt")
	carol.mustRun(carolDir, "commit", "-m", "carol change")
	out, err = carol.run(carolDir, "push", "origin", "main")
	if err == nil || !strings.Contains(out, "forbidden") {
		t.Fatalf("read-only push accepted: %v\n%s", err, out)
	}
	if now, _ := e.git.Snapshot("alice", "priv"); now["refs/heads/main"] != newHead {
		t.Fatal("server ref moved after rejected push")
	}

	// No-access user cannot push to a public repo they can read.
	pubDir := filepath.Join(work, "pub-dave")
	_ = os.WriteFile(filepath.Join(pubDir, "dave.txt"), []byte("x\n"), 0o644)
	dave.mustRun(pubDir, "add", "dave.txt")
	dave.mustRun(pubDir, "commit", "-m", "dave change")
	out, err = dave.run(pubDir, "push", "origin", "main")
	if err == nil || !strings.Contains(out, "forbidden") {
		t.Fatalf("non-collaborator push to public repo accepted: %v\n%s", err, out)
	}

	select {
	case ev := <-e.pushes:
		t.Fatalf("unexpected push event for rejected push: %+v", ev)
	default:
	}
}

func TestGitE2E_UnknownKeyCannotClone(t *testing.T) {
	e := startServer(t)
	eve := newGitClient(t, e, "eve")
	out, err := eve.run(t.TempDir(), "clone", eve.url("alice/pub"), "x")
	if err == nil {
		t.Fatalf("clone with unregistered key succeeded:\n%s", out)
	}
	if !strings.Contains(strings.ToLower(out), "permission denied") {
		t.Fatalf("unexpected failure mode: %s", out)
	}
}
