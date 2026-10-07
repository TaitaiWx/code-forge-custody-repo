package http

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"sync"
	"testing"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/ci"
	"github.com/fengwenxuan/forged/internal/events"
	"github.com/fengwenxuan/forged/internal/oidc"
	"github.com/fengwenxuan/forged/internal/store"
)

// mockOIDCServer is a tiny httptest.Server that implements just enough
// of the OIDC protocol for the forged callback flow to complete:
//   GET /.well-known/openid-configuration  → discovery doc
//   GET /authorize                          → 302 back to redirect_uri w/ code
//   POST /token                             → access_token + id_token
//   GET /userinfo                           → fixed user claims
//
// Use `mock.SetUser(...)` to control what the IdP returns for userinfo.
// Use `mock.CodeFor(code)` after a successful auth flow to inspect what
// was exchanged.
type mockOIDCServer struct {
	mu      sync.Mutex
	srv     *httptest.Server
	wantSub string
	user    oidc.Userinfo
	codes   map[string]bool // active codes
}

func newMockOIDCServer() *mockOIDCServer {
	m := &mockOIDCServer{
		codes: map[string]bool{},
		user: oidc.Userinfo{
			Sub:               "user-12345",
			Email:             "alice@external.example.com",
			EmailVerified:     true,
			PreferredUsername: "alice",
			Name:              "Alice External",
		},
		wantSub: "user-12345",
	}
	mux := http.NewServeMux()
	mux.HandleFunc("/.well-known/openid-configuration", m.handleDiscovery)
	mux.HandleFunc("/authorize", m.handleAuthorize)
	mux.HandleFunc("/token", m.handleToken)
	mux.HandleFunc("/userinfo", m.handleUserinfo)
	m.srv = httptest.NewServer(mux)
	return m
}

// SetUser controls what userinfo the mock returns. Use to test "different
// SSO user logs in" scenarios.
func (m *mockOIDCServer) SetUser(u oidc.Userinfo) {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.user = u
}

func (m *mockOIDCServer) Issuer() string { return m.srv.URL }
func (m *mockOIDCServer) Close()         { m.srv.Close() }

func (m *mockOIDCServer) handleDiscovery(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(oidc.Discovered{
		Issuer:      m.srv.URL,
		AuthURL:     m.srv.URL + "/authorize",
		TokenURL:    m.srv.URL + "/token",
		UserinfoURL: m.srv.URL + "/userinfo",
		JwksURL:     m.srv.URL + "/jwks",
	})
}

// /authorize: a real IdP would show a consent screen; the mock just
// immediately 302's back to redirect_uri with a code + state.
func (m *mockOIDCServer) handleAuthorize(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	redirect := q.Get("redirect_uri")
	state := q.Get("state")
	if redirect == "" {
		http.Error(w, "missing redirect_uri", 400)
		return
	}
	code := "mock-code-" + state[:8]
	m.mu.Lock()
	m.codes[code] = true
	m.mu.Unlock()
	http.Redirect(w, r, redirect+"?code="+code+"&state="+state, http.StatusFound)
}

func (m *mockOIDCServer) handleToken(w http.ResponseWriter, r *http.Request) {
	if err := r.ParseForm(); err != nil {
		http.Error(w, "bad form", 400)
		return
	}
	code := r.Form.Get("code")
	m.mu.Lock()
	ok := m.codes[code]
	delete(m.codes, code) // codes are one-shot
	m.mu.Unlock()
	if !ok {
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(400)
		w.Write([]byte(`{"error":"invalid_grant","error_description":"unknown code"}`))
		return
	}
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(map[string]any{
		"access_token": "mock-access-" + code,
		"token_type":   "Bearer",
		"id_token":     "mock-id-" + code,
		"expires_in":   3600,
	})
}

func (m *mockOIDCServer) handleUserinfo(w http.ResponseWriter, r *http.Request) {
	if r.Header.Get("Authorization") == "" {
		w.WriteHeader(401)
		return
	}
	m.mu.Lock()
	u := m.user
	m.mu.Unlock()
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(u)
}

// newTestHarnessWithOIDC: harness + a mockOIDCServer + a configured
// `oidc.Registry` containing a provider named "mockidp" pointing at
// the mock server.
//
// The returned harness has `.oidcMock` set so tests can configure user
// claims before driving the flow.
type oidcHarness struct {
	*testHarness
	oidcMock *mockOIDCServer
}

func newTestHarnessWithOIDC(t *testing.T) *oidcHarness {
	t.Helper()
	mock := newMockOIDCServer()
	t.Cleanup(mock.Close)

	dir := t.TempDir()
	st, err := store.Open(filepath.Join(dir, "test.db"))
	if err != nil {
		t.Fatalf("store: %v", err)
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

	// Build a real OIDC provider against the mock IdP. `oidc.New` does
	// HTTP discovery — the mock serves /.well-known/openid-configuration
	// pointing at itself, so this works hermetically.
	prov, err := oidc.New(oidc.ProviderConfig{
		Name:         "mockidp",
		DisplayName:  "Mock IdP",
		Issuer:       mock.Issuer(),
		ClientID:     "test-client",
		ClientSecret: "test-secret",
	})
	if err != nil {
		t.Fatalf("oidc.New: %v", err)
	}
	reg := oidc.NewRegistry()
	reg.Register(prov)

	t.Setenv("FORGED_DISABLE_RATE_LIMIT", "1")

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
		OIDC:           reg,
	})
	srv := httptest.NewServer(h)

	th := &testHarness{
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
	})
	return &oidcHarness{testHarness: th, oidcMock: mock}
}
