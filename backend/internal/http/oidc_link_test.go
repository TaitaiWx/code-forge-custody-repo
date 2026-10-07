package http

import (
	"context"
	"io"
	"net/http"
	"net/url"
	"strings"
	"testing"

	"github.com/fengwenxuan/forged/internal/oidc"
)

// driveOIDCLogin runs start → IdP authorize → callback and returns the
// callback's status and body.
func driveOIDCLogin(t *testing.T, th *oidcHarness) (int, string) {
	t.Helper()
	client := noFollowClient(t)
	startResp, err := client.Get(th.srv.URL + "/api/auth/oidc/mockidp/start")
	if err != nil {
		t.Fatalf("start: %v", err)
	}
	startResp.Body.Close()
	idpResp, err := client.Get(startResp.Header.Get("Location"))
	if err != nil {
		t.Fatalf("authorize: %v", err)
	}
	idpResp.Body.Close()
	cb, err := url.Parse(idpResp.Header.Get("Location"))
	if err != nil {
		t.Fatalf("parse callback: %v", err)
	}
	cbReq, _ := http.NewRequest("GET", th.srv.URL+"/api/auth/oidc/mockidp/callback?code="+
		url.QueryEscape(cb.Query().Get("code"))+"&state="+url.QueryEscape(cb.Query().Get("state")), nil)
	for _, c := range startResp.Cookies() {
		cbReq.AddCookie(c)
	}
	cbResp, err := client.Do(cbReq)
	if err != nil {
		t.Fatalf("callback: %v", err)
	}
	defer cbResp.Body.Close()
	body, _ := io.ReadAll(cbResp.Body)
	return cbResp.StatusCode, string(body)
}

// An OIDC provider reporting email_verified=false must not be able to log
// into (and link itself to) an existing local account that owns that email.
func TestOIDC_UnverifiedEmailDoesNotLinkExistingAccount(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithOIDC(t)
	localID := th.createUser("victim", "victimpass1234", true)
	victim, err := th.store.GetUserByID(context.Background(), localID)
	if err != nil {
		t.Fatalf("get victim: %v", err)
	}
	th.oidcMock.SetUser(oidc.Userinfo{
		Sub: "attacker-sub", Email: victim.Email,
		EmailVerified: false, PreferredUsername: "attacker",
	})

	status, body := driveOIDCLogin(t, th)
	if status != http.StatusConflict {
		t.Fatalf("callback status = %d, want 409; body=%s", status, body)
	}
	if !strings.Contains(body, "account settings") || !strings.Contains(body, "administrator") {
		t.Errorf("error should tell the user how to link: %s", body)
	}
	if _, err := th.store.FindUserByIdentity(context.Background(), "oidc:mockidp", "attacker-sub"); err == nil {
		t.Error("unverified identity was linked to the existing account")
	}
	if count, _ := th.store.CountUsers(context.Background()); count != 1 {
		t.Errorf("user count = %d, want 1", count)
	}
}

func TestOIDC_VerifiedEmailLinksExistingAccount(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithOIDC(t)
	localID := th.createUser("alice", "alicepass1234", false)
	alice, err := th.store.GetUserByID(context.Background(), localID)
	if err != nil {
		t.Fatalf("get alice: %v", err)
	}
	th.oidcMock.SetUser(oidc.Userinfo{
		Sub: "alice-sub", Email: alice.Email,
		EmailVerified: true, PreferredUsername: "alice",
	})

	if status, body := driveOIDCLogin(t, th); status != http.StatusFound {
		t.Fatalf("callback status = %d, want 302; body=%s", status, body)
	}
	linked, err := th.store.FindUserByIdentity(context.Background(), "oidc:mockidp", "alice-sub")
	if err != nil || linked.ID != localID {
		t.Errorf("verified email should link to local user %d: %v %+v", localID, err, linked)
	}
}

func TestOIDC_UnverifiedEmailFreeProvisionsNewAccount(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithOIDC(t)
	th.oidcMock.SetUser(oidc.Userinfo{
		Sub: "fresh-sub", Email: "fresh@external.example.com",
		EmailVerified: false, PreferredUsername: "fresh",
	})
	if status, body := driveOIDCLogin(t, th); status != http.StatusFound {
		t.Fatalf("callback status = %d, want 302; body=%s", status, body)
	}
	if _, err := th.store.FindUserByIdentity(context.Background(), "oidc:mockidp", "fresh-sub"); err != nil {
		t.Errorf("new account not provisioned/linked: %v", err)
	}
}
