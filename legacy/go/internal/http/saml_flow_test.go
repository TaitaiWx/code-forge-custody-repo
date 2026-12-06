package http

import (
	"context"
	"crypto/rand"
	"crypto/rsa"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/json"
	"encoding/pem"
	"encoding/xml"
	"errors"
	"html"
	"io"
	"math/big"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"regexp"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/crewjam/saml"
	"github.com/crewjam/saml/logger"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/samlauth"
	"github.com/fengwenxuan/forged/internal/store"
)

// End-to-end SAML SP-initiated login through the real router:
//
//   admin registers IdP via POST /api/admin/sso/providers (stored in
//   sso_providers and resolved by configuration version)
//   → GET  /api/auth/saml/{name}/start      302 to IdP with SAMLRequest
//   → IdP  /sso (crewjam IdentityProvider)  validates AuthnRequest, renders
//                                            auto-POST form with signed
//                                            SAMLResponse
//   → POST /api/auth/saml/{name}/acs        validates, provisions/links the
//                                            user, sets forged_session, 302
//   → GET  /api/auth/me                      authenticated as that user
//
// Negative cases mint responses directly with the IdP's key so each
// validation rule (signature, audience, expiry, replay, InResponseTo) is
// exercised in isolation through the HTTP layer.

const samlProviderName = "corp"

type samlTestIdP struct {
	t   *testing.T
	srv *httptest.Server
	idp *saml.IdentityProvider
	sp  *saml.EntityDescriptor

	mu   sync.Mutex
	sess saml.Session
}

func (f *samlTestIdP) GetSession(w http.ResponseWriter, r *http.Request, req *saml.IdpAuthnRequest) *saml.Session {
	f.mu.Lock()
	defer f.mu.Unlock()
	s := f.sess
	return &s
}

func (f *samlTestIdP) GetServiceProvider(r *http.Request, entityID string) (*saml.EntityDescriptor, error) {
	if f.sp == nil || f.sp.EntityID != entityID {
		return nil, http.ErrNoLocation
	}
	return f.sp, nil
}

func (f *samlTestIdP) setUser(nameID, email string) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.sess = saml.Session{
		ID:             "sess-" + nameID,
		NameID:         nameID,
		NameIDFormat:   string(saml.PersistentNameIDFormat),
		UserEmail:      email,
		UserGivenName:  "Test",
		UserSurname:    "User",
		UserCommonName: "Test User",
		CreateTime:     time.Now(),
		ExpireTime:     time.Now().Add(time.Hour),
	}
}

func samlTestKeyPair(t *testing.T, cn string) (*rsa.PrivateKey, *x509.Certificate, string, string) {
	t.Helper()
	key, err := rsa.GenerateKey(rand.Reader, 2048)
	if err != nil {
		t.Fatal(err)
	}
	tmpl := &x509.Certificate{
		SerialNumber: big.NewInt(time.Now().UnixNano()),
		Subject:      pkix.Name{CommonName: cn},
		NotBefore:    time.Now().Add(-time.Hour),
		NotAfter:     time.Now().Add(24 * time.Hour),
		KeyUsage:     x509.KeyUsageDigitalSignature | x509.KeyUsageKeyEncipherment,
	}
	der, err := x509.CreateCertificate(rand.Reader, tmpl, tmpl, &key.PublicKey, key)
	if err != nil {
		t.Fatal(err)
	}
	cert, _ := x509.ParseCertificate(der)
	certPEM := string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der}))
	keyPEM := string(pem.EncodeToMemory(&pem.Block{Type: "RSA PRIVATE KEY", Bytes: x509.MarshalPKCS1PrivateKey(key)}))
	return key, cert, certPEM, keyPEM
}

func newSAMLTestIdP(t *testing.T) *samlTestIdP {
	t.Helper()
	key, cert, _, _ := samlTestKeyPair(t, "idp.corp.example")
	mux := http.NewServeMux()
	srv := httptest.NewServer(mux)
	t.Cleanup(srv.Close)
	base, _ := url.Parse(srv.URL)
	f := &samlTestIdP{t: t, srv: srv}
	f.idp = &saml.IdentityProvider{
		Key:                     key,
		Signer:                  key,
		Certificate:             cert,
		Logger:                  logger.DefaultLogger,
		MetadataURL:             *base.ResolveReference(&url.URL{Path: "/metadata"}),
		SSOURL:                  *base.ResolveReference(&url.URL{Path: "/sso"}),
		SessionProvider:         f,
		ServiceProviderProvider: f,
	}
	mux.HandleFunc("/metadata", f.idp.ServeMetadata)
	mux.HandleFunc("/sso", f.idp.ServeSSO)
	f.setUser("00u-alice", "alice@corp.example")
	return f
}

func (f *samlTestIdP) metadataXML() string {
	f.t.Helper()
	buf, err := xml.Marshal(f.idp.Metadata())
	if err != nil {
		f.t.Fatal(err)
	}
	return string(buf)
}

// mint builds a signed SAMLResponse addressed to forged's ACS without going
// through /sso, so tests can control InResponseTo, timing and audience.
func (f *samlTestIdP) mint(acsURL, inResponseTo string, now time.Time, audience *saml.EntityDescriptor) string {
	f.t.Helper()
	sp := f.sp
	if audience != nil {
		sp = audience
	}
	req := &saml.IdpAuthnRequest{
		IDP:                     f.idp,
		HTTPRequest:             httptest.NewRequest(http.MethodGet, "/sso", nil),
		ServiceProviderMetadata: sp,
		SPSSODescriptor:         &sp.SPSSODescriptors[0],
		Now:                     now,
		ACSEndpoint:             &saml.IndexedEndpoint{Binding: saml.HTTPPostBinding, Location: acsURL},
		Request: saml.AuthnRequest{
			ID:                          inResponseTo,
			Issuer:                      &saml.Issuer{Value: sp.EntityID},
			IssueInstant:                now,
			Destination:                 f.idp.SSOURL.String(),
			AssertionConsumerServiceURL: acsURL,
		},
	}
	sess := f.GetSession(nil, nil, req)
	if err := (saml.DefaultAssertionMaker{}).MakeAssertion(req, sess); err != nil {
		f.t.Fatal(err)
	}
	if err := req.MakeAssertionEl(); err != nil {
		f.t.Fatal(err)
	}
	if err := req.MakeResponse(); err != nil {
		f.t.Fatal(err)
	}
	form, err := req.PostBinding()
	if err != nil {
		f.t.Fatal(err)
	}
	return form.SAMLResponse
}

type samlHarness struct {
	*testHarness
	idp    *samlTestIdP
	client *http.Client
}

func (sh *samlHarness) acsURL() string {
	return sh.srv.URL + "/api/auth/saml/" + samlProviderName + "/acs"
}

// newSAMLHarness boots forged with an empty SAML registry, registers the
// test IdP through the admin API, and hands forged's SP metadata to the IdP.
func newSAMLHarness(t *testing.T) *samlHarness {
	t.Helper()
	return configureSAMLHarness(t, newTestHarness(t))
}

func configureSAMLHarness(t *testing.T, th *testHarness) *samlHarness {
	t.Helper()
	th.h.SAML = samlauth.NewRegistry()
	// The shared harness key is not 32 bytes; production derives one with
	// DeriveSecretKey, and sso_providers rows are AES-GCM encrypted with it.
	th.h.SecretKey = store.DeriveSecretKey("saml-e2e")
	idp := newSAMLTestIdP(t)

	th.createUser("rootadm", "adminpass1234", true)
	admin := th.loginAs("rootadm", "adminpass1234")
	_, _, spCert, spKey := samlTestKeyPair(t, "forged.corp.example")
	status, body := th.req(http.MethodPost, "/api/admin/sso/providers", admin, map[string]any{
		"kind":         "saml",
		"name":         samlProviderName,
		"display_name": "Corp SSO",
		"config": map[string]any{
			"idp_metadata_xml": idp.metadataXML(),
			"sp_cert_pem":      spCert,
			"sp_key_pem":       spKey,
			"public_url":       th.srv.URL,
		},
	})
	if status != http.StatusCreated {
		t.Fatalf("register SAML provider: %d %s", status, body)
	}
	if _, err := th.store.GetSSOProviderVersion(context.Background(), "saml", samlProviderName); err != nil {
		t.Fatalf("provider not persisted: %v", err)
	}

	status, md := th.req(http.MethodGet, "/api/auth/saml/"+samlProviderName+"/metadata", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("SP metadata: %d %s", status, md)
	}
	var sp saml.EntityDescriptor
	if err := xml.Unmarshal(md, &sp); err != nil {
		t.Fatalf("parse SP metadata: %v", err)
	}
	idp.sp = &sp

	return &samlHarness{testHarness: th, idp: idp, client: noFollowClient(t)}
}

var samlFormField = regexp.MustCompile(`name="(SAMLResponse|RelayState)" value="([^"]*)"`)

// login runs start → IdP → ACS and returns the ACS response.
func (sh *samlHarness) login(returnTo string) *http.Response {
	sh.t.Helper()
	return sh.postACS(sh.signedLoginForm(returnTo))
}

func (sh *samlHarness) signedLoginForm(returnTo string) url.Values {
	sh.t.Helper()
	startURL := sh.srv.URL + "/api/auth/saml/" + samlProviderName + "/start"
	if returnTo != "" {
		startURL += "?return_to=" + url.QueryEscape(returnTo)
	}
	resp, err := sh.client.Get(startURL)
	if err != nil {
		sh.t.Fatalf("start: %v", err)
	}
	resp.Body.Close()
	if resp.StatusCode != http.StatusFound {
		sh.t.Fatalf("start status %d", resp.StatusCode)
	}
	loc := resp.Header.Get("Location")
	if !strings.HasPrefix(loc, sh.idp.srv.URL+"/sso?") || !strings.Contains(loc, "SAMLRequest=") {
		sh.t.Fatalf("start Location = %q", loc)
	}
	return sh.signedFormFromIDP(loc)
}

func (sh *samlHarness) signedFormFromIDP(loc string) url.Values {
	sh.t.Helper()
	resp, err := sh.client.Get(loc)
	if err != nil {
		sh.t.Fatalf("IdP SSO: %v", err)
	}
	page, _ := io.ReadAll(resp.Body)
	resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		sh.t.Fatalf("IdP rejected AuthnRequest: %d %s", resp.StatusCode, page)
	}
	form := url.Values{}
	for _, m := range samlFormField.FindAllStringSubmatch(string(page), -1) {
		form.Set(m[1], html.UnescapeString(m[2]))
	}
	if form.Get("SAMLResponse") == "" {
		sh.t.Fatalf("IdP page has no SAMLResponse: %s", page)
	}
	return form
}

func (sh *samlHarness) postACS(form url.Values) *http.Response {
	sh.t.Helper()
	resp, err := sh.client.PostForm(sh.acsURL(), form)
	if err != nil {
		sh.t.Fatalf("ACS: %v", err)
	}
	return resp
}

func sessionCookie(resp *http.Response) *http.Cookie {
	for _, c := range resp.Cookies() {
		if c.Name == auth.CookieName && c.Value != "" {
			return c
		}
	}
	return nil
}

func (sh *samlHarness) me(c *http.Cookie) httpx.MeResp {
	sh.t.Helper()
	req, _ := http.NewRequest(http.MethodGet, sh.srv.URL+"/api/auth/me", nil)
	req.AddCookie(c)
	var out httpx.MeResp
	resp, err := sh.client.Do(req)
	if err != nil {
		sh.t.Fatal(err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		sh.t.Fatalf("/api/auth/me with SAML session: %d", resp.StatusCode)
	}
	body, _ := io.ReadAll(resp.Body)
	if err := json.Unmarshal(body, &out); err != nil {
		sh.t.Fatal(err)
	}
	return out
}

func TestSAMLE2E_SPInitiatedLoginProvisionsUser(t *testing.T) {
	t.Parallel()
	sh := newSAMLHarness(t)

	status, body := sh.req(http.MethodGet, "/api/auth/saml/providers", nil, nil)
	if status != http.StatusOK || !strings.Contains(string(body), samlProviderName) {
		t.Fatalf("providers list: %d %s", status, body)
	}

	resp := sh.login("/acme/widgets/pulls")
	resp.Body.Close()
	if resp.StatusCode != http.StatusFound {
		t.Fatalf("ACS status %d, want 302", resp.StatusCode)
	}
	if got := resp.Header.Get("Location"); got != "/acme/widgets/pulls" {
		t.Errorf("ACS redirect = %q, want the return_to given at /start", got)
	}
	c := sessionCookie(resp)
	if c == nil {
		t.Fatalf("ACS set no session cookie: %v", resp.Cookies())
	}
	if !c.HttpOnly {
		t.Error("session cookie must be HttpOnly")
	}

	me := sh.me(c)
	if me.Email != "alice@corp.example" || me.Username != "alice" || me.IsAdmin {
		t.Errorf("/me = %+v", me)
	}

	linked, err := sh.store.FindUserByIdentity(context.Background(), "saml:"+samlProviderName, "00u-alice")
	if err != nil {
		t.Fatalf("identity link missing: %v", err)
	}
	if linked.ID != me.ID {
		t.Errorf("identity linked to user %d, session is user %d", linked.ID, me.ID)
	}

	// Second login with the same NameID reuses the account.
	resp = sh.login("")
	resp.Body.Close()
	if resp.StatusCode != http.StatusFound || resp.Header.Get("Location") != samlauth.DefaultReturnPath {
		t.Fatalf("second login: %d → %q", resp.StatusCode, resp.Header.Get("Location"))
	}
	if again := sh.me(sessionCookie(resp)); again.ID != me.ID {
		t.Errorf("second login created user %d, want %d", again.ID, me.ID)
	}
}

func TestSAMLE2E_ExistingEmailRequiresExplicitBinding(t *testing.T) {
	t.Parallel()
	sh := newSAMLHarness(t)
	sh.createUser("bob", "bobpass12345", false)
	sh.idp.setUser("00u-bob", "bob@test.local")

	resp := sh.login("")
	resp.Body.Close()
	if resp.StatusCode != http.StatusConflict || sessionCookie(resp) != nil {
		t.Fatalf("ACS issued an unbound session: status %d", resp.StatusCode)
	}
	if _, err := sh.store.FindUserByIdentity(context.Background(), "saml:"+samlProviderName, "00u-bob"); !errors.Is(err, store.ErrNotFound) {
		t.Errorf("identity lookup = %v, want no binding", err)
	}
}

func TestSAMLE2E_OpenRedirectBlocked(t *testing.T) {
	t.Parallel()
	sh := newSAMLHarness(t)
	for _, rt := range []string{"//evil.example/x", "https://evil.example", "/\\evil.example"} {
		resp := sh.login(rt)
		resp.Body.Close()
		if got := resp.Header.Get("Location"); got != samlauth.DefaultReturnPath {
			t.Errorf("return_to %q → Location %q, want %q", rt, got, samlauth.DefaultReturnPath)
		}
	}
	// IdP-initiated RelayState is sanitized the same way.
	form := url.Values{
		"SAMLResponse": {sh.idp.mint(sh.acsURL(), "", time.Now(), nil)},
		"RelayState":   {"//evil.example"},
	}
	resp := sh.postACS(form)
	resp.Body.Close()
	if got := resp.Header.Get("Location"); got != samlauth.DefaultReturnPath {
		t.Errorf("IdP-initiated RelayState → Location %q", got)
	}
}

func TestSAMLE2E_IdPInitiatedLogin(t *testing.T) {
	t.Parallel()
	sh := newSAMLHarness(t)
	form := url.Values{
		"SAMLResponse": {sh.idp.mint(sh.acsURL(), "", time.Now(), nil)},
		"RelayState":   {"/explore"},
	}
	resp := sh.postACS(form)
	resp.Body.Close()
	if resp.StatusCode != http.StatusFound || resp.Header.Get("Location") != "/explore" {
		t.Fatalf("IdP-initiated: %d → %q", resp.StatusCode, resp.Header.Get("Location"))
	}
	if sessionCookie(resp) == nil {
		t.Fatal("IdP-initiated login set no session cookie")
	}
}

// assertRejected posts form to the ACS and checks that login failed cleanly.
func (sh *samlHarness) assertRejected(name string, form url.Values) {
	sh.t.Helper()
	resp := sh.postACS(form)
	resp.Body.Close()
	if resp.StatusCode != http.StatusBadRequest {
		sh.t.Errorf("%s: ACS status %d, want 400", name, resp.StatusCode)
	}
	if sessionCookie(resp) != nil {
		sh.t.Errorf("%s: ACS issued a session cookie", name)
	}
}

func TestSAMLE2E_RejectsInvalidResponses(t *testing.T) {
	t.Parallel()
	sh := newSAMLHarness(t)
	acs := sh.acsURL()

	t.Run("bad signature", func(t *testing.T) {
		// Sign with a key the SP never saw in the IdP metadata.
		otherKey, _, _, _ := samlTestKeyPair(t, "attacker.example")
		realKey, realSigner := sh.idp.idp.Key, sh.idp.idp.Signer
		sh.idp.idp.Key, sh.idp.idp.Signer = otherKey, otherKey
		resp := sh.idp.mint(acs, "", time.Now(), nil)
		sh.idp.idp.Key, sh.idp.idp.Signer = realKey, realSigner
		sh.assertRejected("bad signature", url.Values{"SAMLResponse": {resp}})
	})

	t.Run("wrong audience", func(t *testing.T) {
		other := *sh.idp.sp
		other.EntityID = "https://other-app.corp.example/saml/metadata"
		sh.assertRejected("wrong audience", url.Values{"SAMLResponse": {sh.idp.mint(acs, "", time.Now(), &other)}})
	})

	t.Run("expired assertion", func(t *testing.T) {
		sh.assertRejected("expired", url.Values{"SAMLResponse": {sh.idp.mint(acs, "", time.Now().Add(-2*time.Hour), nil)}})
	})

	t.Run("unknown InResponseTo", func(t *testing.T) {
		sh.assertRejected("InResponseTo", url.Values{"SAMLResponse": {sh.idp.mint(acs, "id-not-issued-by-forged", time.Now(), nil)}})
	})

	t.Run("replayed assertion", func(t *testing.T) {
		form := url.Values{"SAMLResponse": {sh.idp.mint(acs, "", time.Now(), nil)}}
		resp := sh.postACS(form)
		resp.Body.Close()
		if resp.StatusCode != http.StatusFound {
			t.Fatalf("first use: %d", resp.StatusCode)
		}
		sh.assertRejected("replay", form)
	})

	t.Run("missing and garbage payload", func(t *testing.T) {
		sh.assertRejected("missing", url.Values{})
		sh.assertRejected("garbage", url.Values{"SAMLResponse": {"bm90IHhtbA=="}})
	})

	t.Run("unknown provider", func(t *testing.T) {
		resp, err := sh.client.PostForm(sh.srv.URL+"/api/auth/saml/nope/acs", url.Values{})
		if err != nil {
			t.Fatal(err)
		}
		resp.Body.Close()
		if resp.StatusCode != http.StatusNotFound {
			t.Errorf("unknown provider ACS: %d", resp.StatusCode)
		}
	})
}

func TestSAMLE2E_ReplayOfSPInitiatedResponse(t *testing.T) {
	t.Parallel()
	sh := newSAMLHarness(t)
	form := sh.signedLoginForm("")
	r := sh.postACS(form)
	r.Body.Close()
	if r.StatusCode != http.StatusFound {
		t.Fatalf("first use: %d", r.StatusCode)
	}
	sh.assertRejected("replayed SP-initiated response", form)
}

func TestSAMLE2E_LoginCompletesOnAnotherReplica(t *testing.T) {
	t.Parallel()
	dsn := os.Getenv("FORGED_TEST_SAML_POSTGRES_URL")
	sh := configureSAMLHarness(t, newTestHarnessWithDSN(t, dsn))
	if dsn == "" {
		dsn = sh.h.DBPath
	}
	form := sh.signedLoginForm("/acme/repo")
	peerStore, err := store.Open(dsn)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = peerStore.Close() })
	peer := NewHandler(Deps{
		Store: peerStore, Auth: auth.New(peerStore), SAML: samlauth.NewRegistry(),
		SecretKey: sh.h.SecretKey, PublicURL: sh.srv.URL,
	})
	peerServer := httptest.NewServer(peer)
	t.Cleanup(peerServer.Close)
	acs := peerServer.URL + "/api/auth/saml/" + samlProviderName + "/acs"
	resp, err := sh.client.PostForm(acs, form)
	if err != nil {
		t.Fatal(err)
	}
	resp.Body.Close()
	if resp.StatusCode != http.StatusFound || resp.Header.Get("Location") != "/acme/repo" {
		t.Fatalf("ACS on peer: %d → %q, want 302 → /acme/repo", resp.StatusCode, resp.Header.Get("Location"))
	}
	if cookie := sessionCookie(resp); cookie == nil {
		t.Fatal("ACS on peer did not create a session")
	} else if me := sh.me(cookie); me.Username != "alice" {
		t.Fatalf("session is for %s, want alice", me.Username)
	}
	sh.assertRejected("SP-initiated response already consumed by peer", form)

	form = url.Values{"SAMLResponse": {sh.idp.mint(sh.acsURL(), "", time.Now(), nil)}}
	resp = sh.postACS(form)
	resp.Body.Close()
	if resp.StatusCode != http.StatusFound {
		t.Fatalf("first use of IdP-initiated response: %d", resp.StatusCode)
	}
	resp, err = sh.client.PostForm(acs, form)
	if err != nil {
		t.Fatal(err)
	}
	resp.Body.Close()
	if resp.StatusCode != http.StatusBadRequest || sessionCookie(resp) != nil {
		t.Fatalf("IdP-initiated response already consumed by first replica: %d", resp.StatusCode)
	}
	admin := sh.loginAs("rootadm", "adminpass1234")
	status, body := sh.req(http.MethodDelete, "/api/admin/sso/providers/saml/"+samlProviderName, admin, nil)
	if status != http.StatusNoContent {
		t.Fatalf("remove SAML provider: %d %s", status, body)
	}
	resp, err = sh.client.PostForm(acs, url.Values{})
	if err != nil {
		t.Fatal(err)
	}
	resp.Body.Close()
	if resp.StatusCode != http.StatusNotFound {
		t.Fatalf("callback for removed SAML provider on peer: %d", resp.StatusCode)
	}
}
