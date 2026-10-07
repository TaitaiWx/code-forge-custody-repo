package samlauth

import (
	"encoding/base64"
	"encoding/xml"
	"html"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"regexp"
	"strings"
	"testing"
	"time"

	"github.com/crewjam/saml"
)

// SP-initiated flow, replay protection, and the negative paths the ACS must
// reject. Builds on the fakeIdP helpers in samlauth_test.go.

// respOpts tweaks how fakeIdP mints a SAMLResponse.
type respOpts struct {
	requestID string                 // InResponseTo; "" = IdP-initiated
	now       time.Time              // validity anchor; zero = time.Now()
	spMeta    *saml.EntityDescriptor // overrides the audience the IdP signs for
	session   *saml.Session          // overrides the asserted subject
}

func (f *fakeIdP) makeResponse(p *Provider, o respOpts) string {
	f.t.Helper()
	now := o.now
	if now.IsZero() {
		now = time.Now()
	}
	spMeta := f.sp
	if o.spMeta != nil {
		spMeta = o.spMeta
	}
	sess := f.session
	if o.session != nil {
		sess = o.session
	}
	acs := p.mw.ServiceProvider.AcsURL
	req := &saml.IdpAuthnRequest{
		IDP:                     f.idp,
		HTTPRequest:             &http.Request{URL: &url.URL{}},
		ServiceProviderMetadata: spMeta,
		SPSSODescriptor:         &spMeta.SPSSODescriptors[0],
		Now:                     now,
		ACSEndpoint:             &saml.IndexedEndpoint{Binding: saml.HTTPPostBinding, Location: acs.String()},
		Request: saml.AuthnRequest{
			ID:                          o.requestID,
			Issuer:                      &saml.Issuer{Value: spMeta.EntityID},
			IssueInstant:                now,
			Destination:                 f.idp.SSOURL.String(),
			AssertionConsumerServiceURL: acs.String(),
		},
	}
	if err := (saml.DefaultAssertionMaker{}).MakeAssertion(req, sess); err != nil {
		f.t.Fatalf("make assertion: %v", err)
	}
	if err := req.MakeAssertionEl(); err != nil {
		f.t.Fatalf("make assertion el: %v", err)
	}
	if err := req.MakeResponse(); err != nil {
		f.t.Fatalf("make response: %v", err)
	}
	form, err := req.PostBinding()
	if err != nil {
		f.t.Fatalf("post binding: %v", err)
	}
	return form.SAMLResponse
}

// newProviderWithIdP builds an SP against a fresh fake IdP and registers the
// SP's metadata with the IdP.
func newProviderWithIdP(t *testing.T) (*Provider, *fakeIdP) {
	t.Helper()
	idp := newFakeIdP(t, "alice@example.com", "Alice Test")
	_, _, certPEM, keyPEM := genRSACert(t, "sp.example.com")
	p, err := New(ProviderConfig{
		Name:           "test",
		IdPMetadataURL: idp.metadataURL(),
		SPCertPEM:      certPEM,
		SPKeyPEM:       keyPEM,
		PublicURL:      "https://sp.example.com/",
	})
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	md, err := p.MetadataXML()
	if err != nil {
		t.Fatalf("metadata: %v", err)
	}
	idp.registerSP(md)
	return p, idp
}

func postACS(t *testing.T, p *Provider, samlResponse, relayState string) (*Identity, error) {
	t.Helper()
	form := url.Values{"SAMLResponse": {samlResponse}}
	if relayState != "" {
		form.Set("RelayState", relayState)
	}
	req := httptest.NewRequest(http.MethodPost, "/api/auth/saml/test/acs", strings.NewReader(form.Encode()))
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	return p.AssertionConsumer(req)
}

var formInput = regexp.MustCompile(`name="(SAMLResponse|RelayState)" value="([^"]*)"`)

// TestSAML_SPInitiated_RoundTrip drives StartLogin → the IdP's real SSO
// endpoint (which validates the AuthnRequest) → the auto-POST form → ACS.
func TestSAML_SPInitiated_RoundTrip(t *testing.T) {
	p, idp := newProviderWithIdP(t)

	if p.mw.ServiceProvider.AcsURL.String() != "https://sp.example.com/api/auth/saml/test/acs" {
		t.Fatalf("trailing slash in PublicURL not normalised: %s", p.mw.ServiceProvider.AcsURL.String())
	}

	rec := httptest.NewRecorder()
	if err := p.StartLogin(rec, httptest.NewRequest(http.MethodGet, "/start", nil), "/acme/widgets?tab=prs"); err != nil {
		t.Fatalf("StartLogin: %v", err)
	}
	loc := rec.Header().Get("Location")
	if !strings.HasPrefix(loc, idp.srv.URL+"/sso?") {
		t.Fatalf("StartLogin Location = %q, want IdP SSO URL", loc)
	}
	if u, _ := url.Parse(loc); u.Query().Get("RelayState") != "" {
		t.Errorf("RelayState should not carry the return path: %q", u.Query().Get("RelayState"))
	}

	resp, err := http.Get(loc)
	if err != nil {
		t.Fatalf("GET IdP SSO: %v", err)
	}
	body, _ := io.ReadAll(resp.Body)
	resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("IdP SSO status %d: %s", resp.StatusCode, body)
	}
	fields := map[string]string{}
	for _, m := range formInput.FindAllStringSubmatch(string(body), -1) {
		fields[m[1]] = html.UnescapeString(m[2])
	}
	if fields["SAMLResponse"] == "" {
		t.Fatalf("IdP form has no SAMLResponse: %s", body)
	}

	id, err := postACS(t, p, fields["SAMLResponse"], fields["RelayState"])
	if err != nil {
		t.Fatalf("AssertionConsumer: %v", err)
	}
	if id.NameID != "alice@example.com" || id.Email != "alice@example.com" {
		t.Errorf("identity = %+v", id)
	}
	if id.ReturnTo != "/acme/widgets?tab=prs" {
		t.Errorf("ReturnTo = %q, want the path given to StartLogin", id.ReturnTo)
	}

	// The same response again: its request was consumed, so InResponseTo no
	// longer matches anything pending.
	if _, err := postACS(t, p, fields["SAMLResponse"], ""); err == nil ||
		!strings.Contains(err.Error(), "InResponseTo") {
		t.Errorf("replayed SP-initiated response: err = %v, want InResponseTo rejection", err)
	}
}

func TestSAML_IdPInitiated_ReplayRejected(t *testing.T) {
	p, idp := newProviderWithIdP(t)
	resp := idp.makeResponse(p, respOpts{})
	id, err := postACS(t, p, resp, "/acme/repo")
	if err != nil {
		t.Fatalf("first post: %v", err)
	}
	if id.ReturnTo != "/acme/repo" {
		t.Errorf("ReturnTo = %q, want RelayState path", id.ReturnTo)
	}
	if _, err := postACS(t, p, resp, ""); err == nil || !strings.Contains(err.Error(), "replay") {
		t.Errorf("second post: err = %v, want replay rejection", err)
	}
}

func TestSAML_IdPInitiated_UnsafeRelayStateIgnored(t *testing.T) {
	p, idp := newProviderWithIdP(t)
	for _, rs := range []string{"https://evil.example/x", "//evil.example", "/\\evil.example", "javascript:alert(1)"} {
		id, err := postACS(t, p, idp.makeResponse(p, respOpts{}), rs)
		if err != nil {
			t.Fatalf("%q: %v", rs, err)
		}
		if id.ReturnTo != DefaultReturnPath {
			t.Errorf("RelayState %q → ReturnTo %q, want %q", rs, id.ReturnTo, DefaultReturnPath)
		}
	}
}

func TestSAML_UnknownInResponseToRejected(t *testing.T) {
	p, idp := newProviderWithIdP(t)
	resp := idp.makeResponse(p, respOpts{requestID: "id-never-issued"})
	if _, err := postACS(t, p, resp, ""); err == nil || !strings.Contains(err.Error(), "InResponseTo") {
		t.Errorf("err = %v, want InResponseTo rejection", err)
	}
}

// plainSPMeta returns a copy of the SP metadata without its encryption key,
// so the IdP sends a signed but unencrypted assertion.
func plainSPMeta(sp *saml.EntityDescriptor) *saml.EntityDescriptor {
	out := *sp
	sso := out.SPSSODescriptors[0]
	var keys []saml.KeyDescriptor
	for _, kd := range sso.KeyDescriptors {
		if kd.Use != "encryption" {
			keys = append(keys, kd)
		}
	}
	sso.KeyDescriptors = keys
	out.SPSSODescriptors = []saml.SPSSODescriptor{sso}
	return &out
}

func TestSAML_UnencryptedSignedAssertionAccepted(t *testing.T) {
	p, idp := newProviderWithIdP(t)
	resp := idp.makeResponse(p, respOpts{spMeta: plainSPMeta(idp.sp)})
	raw, _ := base64.StdEncoding.DecodeString(resp)
	if strings.Contains(string(raw), "EncryptedAssertion") {
		t.Fatal("expected a plaintext assertion")
	}
	id, err := postACS(t, p, resp, "")
	if err != nil {
		t.Fatalf("AssertionConsumer: %v", err)
	}
	if id.Email != "alice@example.com" || id.GivenName != "Alice" || id.FamilyName != "Test" {
		t.Errorf("attributes not mapped from OID names: %+v", id)
	}
}

func TestSAML_TamperedResponseRejected(t *testing.T) {
	p, idp := newProviderWithIdP(t)
	raw, err := base64.StdEncoding.DecodeString(idp.makeResponse(p, respOpts{spMeta: plainSPMeta(idp.sp)}))
	if err != nil {
		t.Fatal(err)
	}
	tampered := strings.ReplaceAll(string(raw), "alice@example.com", "mallory@example.com")
	if tampered == string(raw) {
		t.Fatal("tamper had no effect")
	}
	_, err = postACS(t, p, base64.StdEncoding.EncodeToString([]byte(tampered)), "")
	if err == nil {
		t.Fatal("tampered response accepted")
	}
}

func TestSAML_WrongSigningKeyRejected(t *testing.T) {
	p, idp := newProviderWithIdP(t)
	// The IdP's metadata (already loaded by the SP) advertises the original
	// cert; sign with an unrelated key.
	otherKey, _, _, _ := genRSACert(t, "attacker.example.com")
	idp.idp.Key = otherKey
	idp.idp.Signer = otherKey
	if _, err := postACS(t, p, idp.makeResponse(p, respOpts{}), ""); err == nil {
		t.Fatal("response signed by an unknown key accepted")
	}
}

func TestSAML_WrongAudienceRejected(t *testing.T) {
	p, idp := newProviderWithIdP(t)
	other := *idp.sp
	other.EntityID = "https://some-other-sp.example.com/metadata"
	_, err := postACS(t, p, idp.makeResponse(p, respOpts{spMeta: &other}), "")
	if err == nil || !strings.Contains(err.Error(), "Audience") {
		t.Errorf("err = %v, want audience rejection", err)
	}
}

func TestSAML_ExpiredAssertionRejected(t *testing.T) {
	p, idp := newProviderWithIdP(t)
	_, err := postACS(t, p, idp.makeResponse(p, respOpts{now: time.Now().Add(-2 * time.Hour)}), "")
	if err == nil || !strings.Contains(err.Error(), "expired") {
		t.Errorf("err = %v, want expiry rejection", err)
	}
}

func TestSAML_TransientNameIDFallsBackToEmail(t *testing.T) {
	p, idp := newProviderWithIdP(t)
	sess := *idp.session
	sess.NameID = "_a1b2c3-transient"
	sess.NameIDFormat = string(saml.TransientNameIDFormat)
	id, err := postACS(t, p, idp.makeResponse(p, respOpts{session: &sess}), "")
	if err != nil {
		t.Fatalf("AssertionConsumer: %v", err)
	}
	if id.NameID != "alice@example.com" {
		t.Errorf("NameID = %q, want stable email", id.NameID)
	}

	sess.UserEmail = ""
	sess.ID = "no-email"
	if _, err := postACS(t, p, idp.makeResponse(p, respOpts{session: &sess}), ""); err == nil ||
		!strings.Contains(err.Error(), "transient") {
		t.Errorf("transient NameID without email: err = %v", err)
	}
}

func TestSAML_RequestsUnspecifiedNameIDFormat(t *testing.T) {
	p, _ := newProviderWithIdP(t)
	req, err := p.mw.ServiceProvider.MakeAuthenticationRequest("https://idp/sso", saml.HTTPRedirectBinding, saml.HTTPPostBinding)
	if err != nil {
		t.Fatal(err)
	}
	buf, _ := xml.Marshal(req)
	if strings.Contains(string(buf), "nameid-format:transient") {
		t.Errorf("AuthnRequest still asks for a transient NameID: %s", buf)
	}
}

func TestNew_MetadataURLNon200(t *testing.T) {
	srv := httptest.NewServer(http.NotFoundHandler())
	defer srv.Close()
	_, _, certPEM, keyPEM := genRSACert(t, "sp.example.com")
	_, err := New(ProviderConfig{Name: "x", IdPMetadataURL: srv.URL, SPCertPEM: certPEM, SPKeyPEM: keyPEM, PublicURL: "https://sp"})
	if err == nil || !strings.Contains(err.Error(), "HTTP 404") {
		t.Errorf("err = %v, want HTTP 404", err)
	}
}

func TestClassifyAttribute(t *testing.T) {
	cases := []struct {
		name, friendly string
		want           attrKind
	}{
		{"http://schemas.xmlsoap.org/ws/2005/05/identity/claims/emailaddress", "", attrEmail},
		{"urn:oid:0.9.2342.19200300.100.1.3", "mail", attrEmail},
		{"email", "", attrEmail},
		{"http://schemas.xmlsoap.org/ws/2005/05/identity/claims/givenname", "", attrGivenName},
		{"firstName", "", attrGivenName},
		{"urn:oid:2.5.4.42", "", attrGivenName},
		{"http://schemas.xmlsoap.org/ws/2005/05/identity/claims/surname", "", attrFamilyName},
		{"lastName", "", attrFamilyName},
		{"urn:oid:2.5.4.4", "sn", attrFamilyName},
		{"urn:oid:1.3.6.1.4.1.5923.1.1.1.6", "eduPersonPrincipalName", attrOther},
		{"groups", "", attrOther},
	}
	for _, c := range cases {
		if got := classifyAttribute(c.name, c.friendly); got != c.want {
			t.Errorf("classifyAttribute(%q, %q) = %d, want %d", c.name, c.friendly, got, c.want)
		}
	}
}

func TestSafeReturnPath(t *testing.T) {
	cases := map[string]string{
		"":                      DefaultReturnPath,
		"/":                     "/",
		"/acme/repo/pulls/1":    "/acme/repo/pulls/1",
		"//evil.example":        DefaultReturnPath,
		"/\\evil.example":       DefaultReturnPath,
		"https://evil.example":  DefaultReturnPath,
		"repos":                 DefaultReturnPath,
		"/a\r\nSet-Cookie: x=1": DefaultReturnPath,
	}
	for in, want := range cases {
		if got := SafeReturnPath(in); got != want {
			t.Errorf("SafeReturnPath(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestExpiringSet(t *testing.T) {
	now := time.Now()
	s := newExpiringSet(2)
	s.add("a", "1", now.Add(time.Minute), now)
	if v, ok := s.take("a", now); !ok || v != "1" {
		t.Fatalf("take a = %q %v", v, ok)
	}
	if _, ok := s.take("a", now); ok {
		t.Fatal("take is not one-shot")
	}

	s.add("old", "", now.Add(-time.Second), now)
	if _, ok := s.take("old", now); ok {
		t.Fatal("expired entry returned")
	}

	if !s.addIfAbsent("x", "", now.Add(time.Minute), now) || s.addIfAbsent("x", "", now.Add(time.Minute), now) {
		t.Fatal("addIfAbsent should insert once")
	}
	// An expired entry no longer blocks re-insertion.
	if !s.addIfAbsent("y", "", now.Add(time.Second), now) || !s.addIfAbsent("y", "", now.Add(time.Minute), now.Add(2*time.Second)) {
		t.Fatal("expired key should be re-insertable")
	}

	// Full set evicts the entry closest to expiry.
	s = newExpiringSet(2)
	s.add("soon", "", now.Add(time.Second), now)
	s.add("late", "", now.Add(time.Hour), now)
	s.add("new", "", now.Add(time.Hour), now)
	if _, ok := s.take("soon", now); ok {
		t.Error("eviction kept the soonest-expiring entry")
	}
	if _, ok := s.take("late", now); !ok {
		t.Error("eviction dropped a live, later entry")
	}
}
