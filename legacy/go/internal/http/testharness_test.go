package http

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/ci"
	"github.com/fengwenxuan/forged/internal/events"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/registry"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/store/storetest"
)

// Why this file exists: as of Phase 8, internal/http coverage was 0.8%
// even though the package owns the bulk of business logic. Every handler
// had been exercised only end-to-end (scenarios + Playwright) — which means
// a regression that's syntactically valid Go can ship as long as the
// browser test happens to miss it. Handler-level UT closes that hole.
//
// The harness boots a real Handler against a per-test SQLite store (file
// in t.TempDir, not :memory: because some migrations use file-locking
// semantics). Real auth.Service, real events.Emitter, real chi router.
// Optional dependencies (CI, Notify, AI, OIDC, SAML, AuditSink, Registry,
// Storage) are left nil — handlers that branch on them must be tolerant,
// and any new handler that crashes on a nil dep is itself a bug worth
// catching here.

// testHarness wraps a booted Handler with helpers for issuing requests as
// a specific user, asserting status, and decoding JSON.
type testHarness struct {
	t       *testing.T
	h       *Handler
	srv     *httptest.Server
	store   *store.Store
	auth    *auth.Service
	ci      *ci.Engine // optional; set when newTestHarnessWithCI is used
	fakeGit *harnessFakeGit
	cleanup []func()
}

// harnessFakeGit is the minimum git.Service surface the CI engine needs.
// Defined here (not imported from internal/ci's test file) because Go
// test files can't be imported across packages. The shape mirrors what
// `ci.GitService` expects.
type harnessFakeGit struct {
	mu    sync.Mutex
	blobs map[string][]byte
	dirs  map[string][]string
}

func newHarnessFakeGit() *harnessFakeGit {
	return &harnessFakeGit{
		blobs: map[string][]byte{},
		dirs:  map[string][]string{},
	}
}

func (g *harnessFakeGit) Path(owner, name string) string {
	return "/dev/null/" + owner + "/" + name
}

func (g *harnessFakeGit) Blob(owner, name, ref, path string) ([]byte, error) {
	g.mu.Lock()
	defer g.mu.Unlock()
	data, ok := g.blobs[owner+"/"+name+":"+ref+":"+path]
	if !ok {
		return nil, errors.New("blob not found")
	}
	return data, nil
}

func (g *harnessFakeGit) Branches(owner, name string) ([]gitsvc.Branch, error) {
	return nil, nil
}

func (g *harnessFakeGit) BranchCommit(_, _, _ string) (string, error) {
	return "", gitsvc.ErrNotFound
}

func (g *harnessFakeGit) ListDir(owner, name, ref, dir string) []string {
	g.mu.Lock()
	defer g.mu.Unlock()
	return g.dirs[owner+"/"+name+":"+ref+":"+dir]
}

func (g *harnessFakeGit) LastPathChange(_ context.Context, _, _, head, _ string) (string, error) {
	return head, nil
}

// addWorkflow seeds a workflow file at the given ref so the CI trigger
// path discovers it.
func (g *harnessFakeGit) addWorkflow(owner, name, ref, filename, body string) {
	g.mu.Lock()
	defer g.mu.Unlock()
	g.dirs[owner+"/"+name+":"+ref+":.github/workflows"] = append(
		g.dirs[owner+"/"+name+":"+ref+":.github/workflows"], filename)
	g.blobs[owner+"/"+name+":"+ref+":.github/workflows/"+filename] = []byte(body)
}

// newTestHarness boots a fresh forged Handler ready for handler-level UT.
// Rate limiting is disabled package-wide (FORGED_DISABLE_RATE_LIMIT, set in
// TestMain) — UT loops fire many requests, and rate-limiter false-positives
// would mask real bugs.
func newTestHarness(t *testing.T) *testHarness {
	t.Helper()
	return newTestHarnessWithDSN(t, "")
}

func newTestHarnessWithDSN(t *testing.T, dsn string, options ...func(*Deps)) *testHarness {
	t.Helper()

	dir := t.TempDir()
	dbPath := filepath.Join(dir, "test.db")
	if dsn == "" {
		storetest.WriteMigrated(t, dbPath)
		dsn = dbPath
	}
	st, err := store.Open(dsn)
	if err != nil {
		t.Fatalf("open store: %v", err)
	}
	if err := st.Migrate(context.Background()); err != nil {
		t.Fatalf("migrate: %v", err)
	}

	authSvc := auth.New(st)
	em := events.New(st)
	reposDir := filepath.Join(dir, "repos")
	artifactsDir := filepath.Join(dir, "artifacts")
	assetsDir := filepath.Join(dir, "assets")

	deps := Deps{
		Store:          st,
		Auth:           authSvc,
		ReposDir:       reposDir,
		Events:         em,
		ArtifactsDir:   artifactsDir,
		AssetsDir:      assetsDir,
		SecretKey:      []byte("test-secret-key-32-bytes-padding!"),
		RateLimitRPS:   1000,
		RateLimitBurst: 10000,
		DataDir:        dir,
		DBPath:         filepath.Join(dir, "test.db"),
		BackupsDir:     filepath.Join(dir, "backups"),
		HTTPAddr:       "127.0.0.1:0",
	}
	for _, configure := range options {
		configure(&deps)
	}
	h := NewHandler(deps)
	srv := httptest.NewServer(h)

	harness := &testHarness{
		t:     t,
		h:     h,
		srv:   srv,
		store: st,
		auth:  authSvc,
	}
	t.Cleanup(func() {
		srv.Close()
		st.Close()
		for _, fn := range harness.cleanup {
			fn()
		}
	})
	return harness
}

// newTestHarnessWithCI is newTestHarness + a working *ci.Engine wired
// with the real store and a fake git. The engine is NOT Started — no
// worker goroutines, so enqueued pipelines don't actually execute. That's
// exactly what we want: handlers that call h.CI.{Retry,Cancel,Enqueue,
// TriggerManual,VerifyJobToken,Stats} can be tested for the state-machine
// effects without any subprocess invocation.
func newTestHarnessWithCI(t *testing.T) *testHarness {
	t.Helper()

	dir := t.TempDir()
	dbPath := filepath.Join(dir, "test.db")
	storetest.WriteMigrated(t, dbPath)
	st, err := store.Open(dbPath)
	if err != nil {
		t.Fatalf("open store: %v", err)
	}
	if err := st.Migrate(context.Background()); err != nil {
		t.Fatalf("migrate: %v", err)
	}

	authSvc := auth.New(st)
	em := events.New(st)
	fg := newHarnessFakeGit()

	// Build a real CI engine wired to the real store + fake git. We do
	// NOT call Start() — no worker pool means enqueued pipelines won't
	// actually run subprocesses. State-machine paths (CreatePipeline,
	// Enqueue, Cancel, Retry, VerifyJobToken, Stats) still work.
	ciEngine := ci.New(ci.Deps{
		Store:   st,
		Git:     fg,
		WorkDir: filepath.Join(dir, "ci-work"),
		Workers: 1,
	})

	reposDir := filepath.Join(dir, "repos")
	artifactsDir := filepath.Join(dir, "artifacts")
	assetsDir := filepath.Join(dir, "assets")

	h := NewHandler(Deps{
		Store:          st,
		Auth:           authSvc,
		ReposDir:       reposDir,
		Events:         em,
		CI:             ciEngine,
		ArtifactsDir:   artifactsDir,
		AssetsDir:      assetsDir,
		SecretKey:      []byte("test-secret-key-32-bytes-padding!"),
		RateLimitRPS:   1000,
		RateLimitBurst: 10000,
		DataDir:        dir,
		DBPath:         filepath.Join(dir, "test.db"),
		BackupsDir:     filepath.Join(dir, "backups"),
		HTTPAddr:       "127.0.0.1:0",
	})
	srv := httptest.NewServer(h)

	harness := &testHarness{
		t:       t,
		h:       h,
		srv:     srv,
		store:   st,
		auth:    authSvc,
		ci:      ciEngine,
		fakeGit: fg,
	}
	t.Cleanup(func() {
		srv.Close()
		st.Close()
		for _, fn := range harness.cleanup {
			fn()
		}
	})
	return harness
}

// newTestHarnessWithRegistry is newTestHarnessWithCI plus a real
// `registry.BlobStore` (rooted at a temp dir). Unlocks `/v2/*` Docker
// registry and `/api/registry/npm|maven|pypi/*` endpoints — handlers
// branch on `h.Registry != nil`.
func newTestHarnessWithRegistry(t *testing.T) *testHarness {
	t.Helper()

	dir := t.TempDir()
	dbPath := filepath.Join(dir, "test.db")
	storetest.WriteMigrated(t, dbPath)
	st, err := store.Open(dbPath)
	if err != nil {
		t.Fatalf("open store: %v", err)
	}
	if err := st.Migrate(context.Background()); err != nil {
		t.Fatalf("migrate: %v", err)
	}

	authSvc := auth.New(st)
	em := events.New(st)
	fg := newHarnessFakeGit()
	ciEngine := ci.New(ci.Deps{
		Store: st, Git: fg, WorkDir: filepath.Join(dir, "ci-work"), Workers: 1,
	})

	// Real BlobStore rooted at a temp dir. Doesn't need network or
	// auth — the on-disk parts work in test exactly as in prod.
	reg, err := registry.New(dir, st)
	if err != nil {
		t.Fatalf("registry.New: %v", err)
	}

	h := NewHandler(Deps{
		Store:          st,
		Auth:           authSvc,
		ReposDir:       filepath.Join(dir, "repos"),
		Events:         em,
		CI:             ciEngine,
		ArtifactsDir:   filepath.Join(dir, "artifacts"),
		AssetsDir:      filepath.Join(dir, "assets"),
		SecretKey:      []byte("test-secret-key-32-bytes-padding!"),
		RateLimitRPS:   1000,
		RateLimitBurst: 10000,
		DataDir:        dir,
		DBPath:         filepath.Join(dir, "test.db"),
		BackupsDir:     filepath.Join(dir, "backups"),
		HTTPAddr:       "127.0.0.1:0",
		Registry:       reg,
	})
	srv := httptest.NewServer(h)

	harness := &testHarness{
		t:       t,
		h:       h,
		srv:     srv,
		store:   st,
		auth:    authSvc,
		ci:      ciEngine,
		fakeGit: fg,
	}
	t.Cleanup(func() {
		srv.Close()
		st.Close()
		for _, fn := range harness.cleanup {
			fn()
		}
	})
	return harness
}

// createUser seeds a user via the store directly. Returns the user ID.
// Use this instead of POSTing to /api/auth/register because some tests
// want users that exist before any HTTP traffic.
func (h *testHarness) createUser(username, password string, admin bool) int64 {
	h.t.Helper()
	id, err := h.store.CreateUser(context.Background(), username, username+"@test.local", password, admin)
	if err != nil {
		h.t.Fatalf("createUser %q: %v", username, err)
	}
	return id
}

// loginAs returns a cookie jar (session + csrf) for the given user. The
// jar can be passed to req() to issue authenticated requests.
type session struct {
	cookieJar string
	csrf      string
}

func (h *testHarness) loginAs(username, password string) *session {
	h.t.Helper()
	body, _ := json.Marshal(map[string]string{"username": username, "password": password})
	resp, err := http.Post(h.srv.URL+"/api/auth/login", "application/json", bytes.NewReader(body))
	if err != nil {
		h.t.Fatalf("login %q: %v", username, err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		buf, _ := io.ReadAll(resp.Body)
		h.t.Fatalf("login %q: status %d body %s", username, resp.StatusCode, buf)
	}
	cookies := resp.Cookies()
	if len(cookies) == 0 {
		h.t.Fatalf("login %q: no cookies set", username)
	}
	s := &session{}
	parts := make([]string, 0, len(cookies))
	for _, c := range cookies {
		parts = append(parts, c.Name+"="+c.Value)
		if c.Name == "forged_csrf" {
			s.csrf = c.Value
		}
	}
	s.cookieJar = joinCookies(parts)
	return s
}

func joinCookies(parts []string) string {
	if len(parts) == 0 {
		return ""
	}
	out := parts[0]
	for _, p := range parts[1:] {
		out += "; " + p
	}
	return out
}

// req issues an HTTP request and returns (status, body). For mutations,
// pass sess to attach session+csrf headers; pass nil for anonymous.
func (h *testHarness) req(method, path string, sess *session, body any) (int, []byte) {
	h.t.Helper()
	var rdr io.Reader
	if body != nil {
		buf, err := json.Marshal(body)
		if err != nil {
			h.t.Fatalf("marshal body: %v", err)
		}
		rdr = bytes.NewReader(buf)
	}
	req, err := http.NewRequest(method, h.srv.URL+path, rdr)
	if err != nil {
		h.t.Fatalf("build req: %v", err)
	}
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	if sess != nil {
		req.Header.Set("Cookie", sess.cookieJar)
		req.Header.Set("X-CSRF-Token", sess.csrf)
	}
	client := &http.Client{Timeout: 10 * time.Second}
	resp, err := client.Do(req)
	if err != nil {
		h.t.Fatalf("do req %s %s: %v", method, path, err)
	}
	defer resp.Body.Close()
	out, _ := io.ReadAll(resp.Body)
	return resp.StatusCode, out
}

// reqJSON is req() that also decodes the response into the provided target.
// Fails the test if decode fails (callers should pass a target type they
// expect the handler to return — wrong type = test bug, not handler bug).
func (h *testHarness) reqJSON(method, path string, sess *session, body any, target any) int {
	h.t.Helper()
	status, raw := h.req(method, path, sess, body)
	if target != nil && len(raw) > 0 {
		if err := json.Unmarshal(raw, target); err != nil {
			h.t.Fatalf("decode %s %s: %v\nbody: %s", method, path, err, raw)
		}
	}
	return status
}
