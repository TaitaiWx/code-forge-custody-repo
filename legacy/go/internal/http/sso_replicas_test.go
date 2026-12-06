package http

import (
	"context"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/oidc"
	"github.com/fengwenxuan/forged/internal/store"
)

func TestSSOProviderChangesTakeEffectOnAnotherReplica(t *testing.T) {
	t.Parallel()
	dsn := os.Getenv("FORGED_TEST_SSO_POSTGRES_URL")
	first := newTestHarnessWithDSN(t, dsn)
	first.h.OIDC = oidc.NewRegistry()
	first.h.SecretKey = store.DeriveSecretKey("shared-sso-fixture")
	if dsn == "" {
		dsn = first.h.DBPath
	}
	peerStore, err := store.Open(dsn)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = peerStore.Close() })
	peer := NewHandler(Deps{Store: peerStore, Auth: auth.New(peerStore), OIDC: oidc.NewRegistry(), SecretKey: first.h.SecretKey})
	peerServer := httptest.NewServer(peer)
	t.Cleanup(peerServer.Close)
	client := noFollowClient(t)
	request := func(path string) (int, string) {
		t.Helper()
		resp, err := client.Get(peerServer.URL + path)
		if err != nil {
			t.Fatal(err)
		}
		defer resp.Body.Close()
		if resp.StatusCode == http.StatusFound {
			return resp.StatusCode, resp.Header.Get("Location")
		}
		body, err := io.ReadAll(resp.Body)
		if err != nil {
			t.Fatal(err)
		}
		return resp.StatusCode, string(body)
	}

	first.createUser("ssoadmin", "adminpass1234", true)
	admin := first.loginAs("ssoadmin", "adminpass1234")
	tokenRequested := make(chan struct{}, 1)
	releaseToken, resumeToken := context.WithCancel(t.Context())
	defer resumeToken()
	idp := newMockOIDCServerWithTokenHook(func(ctx context.Context) {
		tokenRequested <- struct{}{}
		select {
		case <-releaseToken.Done():
		case <-ctx.Done():
		}
	})
	t.Cleanup(idp.Close)
	const adminPath = "/api/admin/sso/providers"
	const loginPath = "/api/auth/oidc/corp/start"
	upsert := func(name, clientID string, want int) {
		t.Helper()
		status, body := first.req(http.MethodPost, adminPath, admin, map[string]any{
			"kind": "oidc", "name": "corp", "display_name": name,
			"config": map[string]any{"issuer": idp.Issuer(), "client_id": clientID, "client_secret": "test-secret"},
		})
		if status != want {
			t.Fatalf("save provider: %d %s", status, body)
		}
	}
	assertClient := func(want string) {
		t.Helper()
		status, location := request(loginPath)
		redirect, err := url.Parse(location)
		if status != http.StatusFound || err != nil || redirect.Query().Get("client_id") != want {
			t.Fatalf("peer login: %d %q, want client_id=%q", status, location, want)
		}
	}

	upsert("Initial sign-in", "test-client", http.StatusCreated)
	assertClient("test-client")
	callback := startManagedOIDCCallback(t, client, peerServer.URL+loginPath)
	type callbackResult struct {
		status  int
		session bool
		err     error
	}
	finished := make(chan callbackResult, 1)
	go func() {
		resp, err := client.Do(callback)
		if err != nil {
			finished <- callbackResult{err: err}
			return
		}
		defer resp.Body.Close()
		finished <- callbackResult{status: resp.StatusCode, session: sessionCookie(resp) != nil}
	}()
	select {
	case <-tokenRequested:
	case <-time.After(5 * time.Second):
		t.Fatal("callback did not reach OIDC token exchange")
	}
	upsert("Updated sign-in", "replacement-client", http.StatusCreated)
	resumeToken()
	select {
	case result := <-finished:
		if result.err != nil || result.status != http.StatusConflict || result.session {
			t.Fatalf("config changed during token exchange: %+v", result)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("OIDC callback did not finish")
	}
	assertClient("replacement-client")
	upsert("Invalid change", "", http.StatusBadRequest)
	assertClient("replacement-client")
	if status, body := request("/api/auth/oidc/providers"); status != http.StatusOK || !strings.Contains(body, "Updated sign-in") {
		t.Fatalf("peer provider list: %d %s", status, body)
	}
	status, body := first.req(http.MethodDelete, adminPath+"/oidc/corp", admin, nil)
	if status != http.StatusNoContent {
		t.Fatalf("remove provider: %d %s", status, body)
	}
	if status, body := request(loginPath); status != http.StatusNotFound {
		t.Fatalf("peer still serves removed provider: %d %s", status, body)
	}
	if status, body := request("/api/auth/oidc/corp/callback"); status != http.StatusNotFound {
		t.Fatalf("peer still accepts callback for removed provider: %d %s", status, body)
	}
	if status, body := request("/api/auth/oidc/providers"); status != http.StatusOK || strings.Contains(body, "corp") {
		t.Fatalf("peer list still contains removed provider: %d %s", status, body)
	}
}

func startManagedOIDCCallback(t *testing.T, client *http.Client, startURL string) *http.Request {
	t.Helper()
	start, err := client.Get(startURL)
	if err != nil {
		t.Fatal(err)
	}
	start.Body.Close()
	if start.StatusCode != http.StatusFound {
		t.Fatalf("start managed OIDC: %d", start.StatusCode)
	}
	response, err := client.Get(start.Header.Get("Location"))
	if err != nil {
		t.Fatal(err)
	}
	response.Body.Close()
	if response.StatusCode != http.StatusFound {
		t.Fatalf("authorize managed OIDC: %d", response.StatusCode)
	}
	callback, err := http.NewRequestWithContext(t.Context(), http.MethodGet, response.Header.Get("Location"), nil)
	if err != nil {
		t.Fatal(err)
	}
	for _, cookie := range start.Cookies() {
		callback.AddCookie(cookie)
	}
	return callback
}
