package http

import (
	"context"
	"errors"
	"net/http"
	"net/url"
	"os"
	"strconv"
	"testing"

	"github.com/fengwenxuan/forged/internal/oidc"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/store/storetest"
)

type identityTestResponse struct {
	status  int
	header  http.Header
	cookies []*http.Cookie
	session *http.Cookie
}

func TestOIDCExplicitIdentityLinkAndUnlink(t *testing.T) {
	testOIDCIdentityLinkAndUnlink(t, newTestHarnessWithOIDC(t))
}

func TestOIDCExplicitIdentityLinkAndUnlinkPostgres(t *testing.T) {
	testOIDCIdentityLinkAndUnlink(t, newTestHarnessWithOIDCDSN(t, ssoIdentityPostgresSchema(t)))
}

func testOIDCIdentityLinkAndUnlink(t *testing.T, h *oidcHarness) {
	t.Helper()
	ownerID := h.createUser("link-owner", "test-password-one", false)
	h.createUser("other-owner", "test-password-two", false)
	owner := h.loginAs("link-owner", "test-password-one")
	other := h.loginAs("other-owner", "test-password-two")
	client := noFollowClient(t)
	get := func(address, cookies string) identityTestResponse {
		t.Helper()
		req, err := http.NewRequest(http.MethodGet, address, nil)
		if err != nil {
			t.Fatal(err)
		}
		if cookies != "" {
			req.Header.Set("Cookie", cookies)
		}
		response, err := client.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		response.Body.Close()
		return identityTestResponse{response.StatusCode, response.Header, response.Cookies(), sessionCookie(response)}
	}
	h.oidcMock.SetUser(oidc.Userinfo{Sub: "link-subject", Email: "external@example.test", EmailVerified: true})
	intentURL := beginIdentityLink(t, h.testHarness, owner, "oidc/mockidp")
	callback := get(intentURL, "").header.Get("Location")
	if got := get(callback, other.cookieJar).status; got != http.StatusNotFound {
		t.Fatalf("wrong browser received link proof: %d", got)
	}
	result := get(callback, owner.cookieJar)
	token := identityConfirmationToken(t, result.status, result.header.Get("Location"), result.session)
	if _, err := h.store.FindUserByIdentity(context.Background(), "oidc:mockidp", "link-subject"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("callback linked the account before confirmation: %v", err)
	}
	key := confirmIdentityLink(t, h.testHarness, owner, other, token)
	if key.UserID != 0 || key.Issuer != "" {
		t.Fatal("confirmation leaked internal ownership fields")
	}
	linked, err := h.store.FindUserByIdentity(context.Background(), "oidc:mockidp", "link-subject")
	if err != nil || linked.ID != ownerID {
		t.Fatalf("incorrect linked account: %v", err)
	}
	start := h.srv.URL + "/api/auth/oidc/mockidp/start"
	signIn := func() identityTestResponse {
		response := get(start, "")
		var cookies string
		for _, cookie := range response.cookies {
			cookies += cookie.Name + "=" + cookie.Value + "; "
		}
		return get(get(response.header.Get("Location"), "").header.Get("Location"), cookies)
	}
	signInResult := signIn()
	if signInResult.status != http.StatusFound || signInResult.session == nil {
		t.Fatalf("bound identity could not sign in: %d", signInResult.status)
	}
	target := "/api/account/identities/" + strconv.FormatInt(key.ID, 10)
	if status, _ := h.req(http.MethodDelete, target, owner, map[string]string{}); status != http.StatusConflict {
		t.Fatalf("unlink without alternate method = %d", status)
	}
	if status, body := h.req(http.MethodDelete, target, owner, map[string]string{"password": "test-password-one"}); status != http.StatusNoContent {
		t.Fatalf("unlink = %d %s", status, body)
	}
	if got := get(h.srv.URL+"/api/auth/me", owner.cookieJar).status; got != http.StatusUnauthorized {
		t.Fatalf("unlink left the original session active: %d", got)
	}
	if got := get(h.srv.URL+"/api/auth/me", signInResult.session.String()).status; got != http.StatusUnauthorized {
		t.Fatalf("unlink left the external session active: %d", got)
	}
	if result := signIn(); result.status != http.StatusForbidden || result.session != nil {
		t.Fatalf("unlinked identity could create a new account session: %d", result.status)
	}
}

func TestSAMLExplicitIdentityLinkWithoutCrossSiteSessionCookie(t *testing.T) {
	testSAMLIdentityLinkWithoutCrossSiteSessionCookie(t, newSAMLHarness(t))
}

func TestSAMLExplicitIdentityLinkWithoutCrossSiteSessionCookiePostgres(t *testing.T) {
	testSAMLIdentityLinkWithoutCrossSiteSessionCookie(t, configureSAMLHarness(t, newTestHarnessWithDSN(t, ssoIdentityPostgresSchema(t))))
}

func ssoIdentityPostgresSchema(t *testing.T) string {
	t.Helper()
	dsn := os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL")
	if dsn == "" {
		t.Skip("PostgreSQL integration database is required")
	}
	return storetest.PostgresSchema(t, dsn)
}

func testSAMLIdentityLinkWithoutCrossSiteSessionCookie(t *testing.T, sh *samlHarness) {
	t.Helper()
	ownerID := sh.createUser("link-owner", "test-password-one", false)
	sh.createUser("other-owner", "test-password-two", false)
	owner := sh.loginAs("link-owner", "test-password-one")
	other := sh.loginAs("other-owner", "test-password-two")
	sh.idp.setUser("directory-link", "external@example.test")
	loc := beginIdentityLink(t, sh.testHarness, owner, "saml/"+samlProviderName)
	form := sh.signedFormFromIDP(loc)
	result := sh.postACS(form)
	result.Body.Close()
	token := identityConfirmationToken(t, result.StatusCode, result.Header.Get("Location"), sessionCookie(result))
	if _, err := sh.store.FindUserByIdentity(context.Background(), "saml:"+samlProviderName, "directory-link"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("SAML ACS linked identity without confirmation: %v", err)
	}
	confirmIdentityLink(t, sh.testHarness, owner, other, token)
	resp := sh.login("")
	resp.Body.Close()
	if resp.StatusCode != http.StatusFound || sessionCookie(resp) == nil {
		t.Fatalf("SAML sign-in after link = %d", resp.StatusCode)
	}
	if account := sh.me(sessionCookie(resp)); account.ID != ownerID {
		t.Fatalf("SAML login resolved another account: %s", account.Username)
	}
}

func beginIdentityLink(t *testing.T, h *testHarness, owner *session, provider string) string {
	t.Helper()
	var response struct {
		URL string `json:"authorization_url"`
	}
	status := h.reqJSON(http.MethodPost, "/api/account/identities/"+provider+"/begin", owner, map[string]string{}, &response)
	if status != http.StatusOK || response.URL == "" {
		t.Fatalf("begin %s link returned %d", provider, status)
	}
	return response.URL
}

func identityConfirmationToken(t *testing.T, status int, redirect string, session *http.Cookie) string {
	t.Helper()
	location, err := url.Parse(redirect)
	if status != http.StatusSeeOther || err != nil || location.Path != "/account" || session != nil {
		t.Fatalf("callback did not return an approval without a new session: %d", status)
	}
	values, err := url.ParseQuery(location.Fragment)
	if err != nil || values.Get("identity-link") == "" {
		t.Fatal("callback approval missing")
	}
	return values.Get("identity-link")
}

func confirmIdentityLink(t *testing.T, h *testHarness, owner, other *session, token string) store.SSOIdentity {
	t.Helper()
	body := map[string]string{"token": token}
	if status, _ := h.req(http.MethodPost, "/api/account/identities/confirm", other, body); status != http.StatusNotFound {
		t.Fatalf("wrong session confirmed proof: %d", status)
	}
	if status, _ := h.req(http.MethodPost, "/api/account/identities/preview", owner, body); status != http.StatusOK {
		t.Fatalf("preview proof: %d", status)
	}
	var identity store.SSOIdentity
	if status := h.reqJSON(http.MethodPost, "/api/account/identities/confirm", owner, body, &identity); status != http.StatusCreated {
		t.Fatalf("confirm proof: %d", status)
	}
	if status, _ := h.req(http.MethodPost, "/api/account/identities/confirm", owner, body); status != http.StatusNotFound {
		t.Fatalf("confirmation was replayed: %d", status)
	}
	return identity
}
