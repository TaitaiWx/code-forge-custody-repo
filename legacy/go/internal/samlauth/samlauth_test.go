package samlauth

import (
	"crypto/rand"
	"crypto/rsa"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/base64"
	"encoding/pem"
	"encoding/xml"
	"fmt"
	"math/big"
	"net/http"
	"net/http/httptest"
	"net/url"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/crewjam/saml"
	"github.com/crewjam/saml/logger"

	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/store/storetest"
)

// Full SAML ACS round-trip: spin up a fake IdP, register a forged SP
// against its metadata, drive an authn flow end-to-end, POST the
// resulting SAMLResponse to AssertionConsumer, and verify the Identity
// we get back.
//
// Why this matters: the CHANGELOG previously said "SAML tested only at
// metadata stage; full ACS round-trip not verified." This file closes
// that gap. A regression that breaks signature validation, NameID
// parsing, or email attribute extraction now fails fast in `go test`
// instead of in production after an IT manager has spent two hours
// configuring Okta.

// ---------------- helpers ----------------

func newTestProvider(t *testing.T, cfg ProviderConfig) (*Provider, error) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "saml.db")
	storetest.WriteMigrated(t, path)
	st, err := store.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	return New(cfg, st)
}

func genRSACert(t *testing.T, commonName string) (*rsa.PrivateKey, *x509.Certificate, string, string) {
	t.Helper()
	priv, err := rsa.GenerateKey(rand.Reader, 2048)
	if err != nil {
		t.Fatalf("gen key: %v", err)
	}
	tmpl := &x509.Certificate{
		SerialNumber:          big.NewInt(1),
		Subject:               pkix.Name{CommonName: commonName},
		NotBefore:             time.Now().Add(-time.Hour),
		NotAfter:              time.Now().Add(24 * time.Hour),
		KeyUsage:              x509.KeyUsageDigitalSignature | x509.KeyUsageCertSign,
		ExtKeyUsage:           []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth, x509.ExtKeyUsageClientAuth},
		IsCA:                  true,
		BasicConstraintsValid: true,
	}
	der, err := x509.CreateCertificate(rand.Reader, tmpl, tmpl, &priv.PublicKey, priv)
	if err != nil {
		t.Fatalf("create cert: %v", err)
	}
	cert, _ := x509.ParseCertificate(der)
	certPEM := string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der}))
	keyPEM := string(pem.EncodeToMemory(&pem.Block{Type: "RSA PRIVATE KEY",
		Bytes: x509.MarshalPKCS1PrivateKey(priv)}))
	return priv, cert, certPEM, keyPEM
}

// fakeIdP wraps crewjam/saml's IdentityProvider with a session provider
// that returns a pre-set session (so the IdP doesn't try to render a
// login UI). The IdP serves metadata + SSO endpoints on an httptest server.
type fakeIdP struct {
	t       *testing.T
	srv     *httptest.Server
	idp     *saml.IdentityProvider
	sp      *saml.EntityDescriptor // SP metadata (forged side)
	session *saml.Session
}

type oneShotSessionProvider struct {
	sess *saml.Session
}

func (s *oneShotSessionProvider) GetSession(w http.ResponseWriter, r *http.Request, req *saml.IdpAuthnRequest) *saml.Session {
	return s.sess
}

type fixedSPProvider struct {
	sp *saml.EntityDescriptor
}

func (p *fixedSPProvider) GetServiceProvider(r *http.Request, entityID string) (*saml.EntityDescriptor, error) {
	if p.sp == nil {
		return nil, fmt.Errorf("no SP registered")
	}
	return p.sp, nil
}

// newFakeIdP returns an IdP serving metadata + SSO on a real httptest
// server. The IdP will accept any SAMLRequest from `forgedSPMetadata`
// and respond with an assertion identifying `userEmail`.
func newFakeIdP(t *testing.T, userEmail, userName string) *fakeIdP {
	t.Helper()
	// genRSACert returns the SAME key whose cert it signs. Using a fresh
	// key here would make signature verification fail (IdP advertises
	// cert K1's pubkey but signs with K2's privkey).
	key, cert, _, _ := genRSACert(t, "idp.example.com")

	// Boot the server first so we have a URL.
	mux := http.NewServeMux()
	srv := httptest.NewServer(mux)
	t.Cleanup(srv.Close)

	idpURL, _ := url.Parse(srv.URL)
	metadataURL := *idpURL
	metadataURL.Path = "/metadata"
	ssoURL := *idpURL
	ssoURL.Path = "/sso"

	sess := &saml.Session{
		ID:             "test-session",
		NameID:         userEmail,
		NameIDFormat:   string(saml.EmailAddressNameIDFormat),
		UserName:       userName,
		UserEmail:      userEmail,
		UserCommonName: userName,
		UserGivenName:  strings.Split(userName, " ")[0],
		UserSurname:    "Test",
		CreateTime:     time.Now(),
		ExpireTime:     time.Now().Add(time.Hour),
	}

	idp := &saml.IdentityProvider{
		Key:             key,
		Signer:          key,
		Certificate:     cert,
		Logger:          logger.DefaultLogger,
		MetadataURL:     metadataURL,
		SSOURL:          ssoURL,
		SessionProvider: &oneShotSessionProvider{sess: sess},
		// SP metadata is filled in later once the forged SP exists.
		ServiceProviderProvider: &fixedSPProvider{},
		ValidDuration:           ptrDuration(time.Hour),
	}
	mux.HandleFunc("/metadata", idp.ServeMetadata)
	mux.HandleFunc("/sso", idp.ServeSSO)

	return &fakeIdP{t: t, srv: srv, idp: idp, session: sess}
}

func ptrDuration(d time.Duration) *time.Duration { return &d }

// registerSP teaches the IdP about the forged SP's metadata so its
// ServiceProviderProvider lookup succeeds during the SSO flow.
func (f *fakeIdP) registerSP(spMetadataXML []byte) {
	f.t.Helper()
	var sp saml.EntityDescriptor
	if err := xml.Unmarshal(spMetadataXML, &sp); err != nil {
		f.t.Fatalf("parse SP metadata: %v", err)
	}
	f.sp = &sp
	f.idp.ServiceProviderProvider = &fixedSPProvider{sp: &sp}
}

func (f *fakeIdP) metadataURL() string { return f.srv.URL + "/metadata" }

// ---------------- the round-trip ----------------

// Build a SAMLResponse for the given SP directly through crewjam (skipping
// the redirect → AuthnRequest decode dance). This is the same shape an
// IdP would send to /acs.
func (f *fakeIdP) makeSignedResponseFor(spProvider *Provider) (samlResponseB64, relayState string) {
	f.t.Helper()
	// Build an IdpAuthnRequest manually. The fields the response builder
	// needs: ACSEndpoint (from SP metadata), Request (AuthnRequest), etc.
	acs := spProvider.mw.ServiceProvider.AcsURL
	req := &saml.IdpAuthnRequest{
		IDP:                     f.idp,
		HTTPRequest:             &http.Request{URL: &url.URL{}},
		ServiceProviderMetadata: f.sp,
		SPSSODescriptor:         &f.sp.SPSSODescriptors[0],
		Now:                     time.Now(),
		ACSEndpoint: &saml.IndexedEndpoint{
			Binding:  saml.HTTPPostBinding,
			Location: acs.String(),
		},
		// Unsolicited response (IdP-initiated SSO): empty ID so the
		// Response has no InResponseTo. The Okta app catalog / Azure
		// SSO tile flow uses this binding. forged's AssertionConsumer
		// allows it via AllowIDPInitiated=true on the SP config.
		Request: saml.AuthnRequest{
			Issuer:                      &saml.Issuer{Value: f.sp.EntityID},
			IssueInstant:                time.Now(),
			Destination:                 f.idp.SSOURL.String(),
			AssertionConsumerServiceURL: acs.String(),
		},
	}
	maker := saml.DefaultAssertionMaker{}
	if err := maker.MakeAssertion(req, f.session); err != nil {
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
	return form.SAMLResponse, ""
}

// ---------------- tests ----------------

func TestSAML_AssertionConsumer_RoundTrip(t *testing.T) {
	// 1. Stand up the fake IdP.
	idp := newFakeIdP(t, "alice@example.com", "Alice Test")

	// 2. Generate SP cert/key + build the forged Provider against the
	//    IdP's metadata URL.
	_, _, spCertPEM, spKeyPEM := genRSACert(t, "sp.example.com")
	publicURL := "https://sp.example.com"
	provider, err := newTestProvider(t, ProviderConfig{
		Name:           "test",
		DisplayName:    "Test IdP",
		IdPMetadataURL: idp.metadataURL(),
		SPCertPEM:      spCertPEM,
		SPKeyPEM:       spKeyPEM,
		PublicURL:      publicURL,
	})
	if err != nil {
		t.Fatalf("samlauth.New: %v", err)
	}
	if provider.Name() != "test" {
		t.Errorf("Name: %q", provider.Name())
	}
	if provider.DisplayName() != "Test IdP" {
		t.Errorf("DisplayName: %q", provider.DisplayName())
	}

	// 3. SP metadata is what the IdP needs to validate AuthnRequests.
	spMetadata, err := provider.MetadataXML()
	if err != nil {
		t.Fatalf("MetadataXML: %v", err)
	}
	if !strings.Contains(string(spMetadata), "EntityDescriptor") {
		t.Errorf("SP metadata missing EntityDescriptor element: %s", spMetadata)
	}
	idp.registerSP(spMetadata)

	// 4. IdP produces a signed SAMLResponse for our SP.
	samlResp, _ := idp.makeSignedResponseFor(provider)
	if samlResp == "" {
		t.Fatal("IdP returned empty SAMLResponse")
	}
	// Sanity: it's valid base64.
	if _, err := base64.StdEncoding.DecodeString(samlResp); err != nil {
		t.Fatalf("SAMLResponse not base64: %v", err)
	}

	// 5. POST it to AssertionConsumer.
	form := url.Values{}
	form.Set("SAMLResponse", samlResp)
	req := httptest.NewRequest("POST", publicURL+"/api/auth/saml/test/acs",
		strings.NewReader(form.Encode()))
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")

	identity, err := provider.AssertionConsumer(req)
	if err != nil {
		t.Fatalf("AssertionConsumer: %v", err)
	}

	// 6. The asserted identity must match what the IdP session said.
	if identity.NameID != "alice@example.com" {
		t.Errorf("NameID: %q (want alice@example.com)", identity.NameID)
	}
	if identity.Email != "alice@example.com" {
		t.Errorf("Email: %q (want alice@example.com)", identity.Email)
	}
}

// ACS with no SAMLResponse → clean error, no panic.
func TestSAML_AssertionConsumer_MissingResponse(t *testing.T) {
	idp := newFakeIdP(t, "alice@example.com", "Alice")
	_, _, spCertPEM, spKeyPEM := genRSACert(t, "sp.example.com")
	provider, err := newTestProvider(t, ProviderConfig{
		Name:           "test",
		IdPMetadataURL: idp.metadataURL(),
		SPCertPEM:      spCertPEM, SPKeyPEM: spKeyPEM,
		PublicURL: "https://sp.example.com",
	})
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	req := httptest.NewRequest("POST", "/acs", strings.NewReader(""))
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	_, err = provider.AssertionConsumer(req)
	if err == nil {
		t.Error("expected error on missing SAMLResponse")
	}
	if !strings.Contains(err.Error(), "no SAMLResponse") {
		t.Errorf("error should mention missing response: %v", err)
	}
}

// ACS with garbage in SAMLResponse → error, no panic.
func TestSAML_AssertionConsumer_GarbageResponse(t *testing.T) {
	idp := newFakeIdP(t, "alice@example.com", "Alice")
	_, _, spCertPEM, spKeyPEM := genRSACert(t, "sp.example.com")
	provider, _ := newTestProvider(t, ProviderConfig{
		Name:           "test",
		IdPMetadataURL: idp.metadataURL(),
		SPCertPEM:      spCertPEM, SPKeyPEM: spKeyPEM,
		PublicURL: "https://sp.example.com",
	})

	form := url.Values{}
	form.Set("SAMLResponse", base64.StdEncoding.EncodeToString([]byte("garbage")))
	req := httptest.NewRequest("POST", "/acs", strings.NewReader(form.Encode()))
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	_, err := provider.AssertionConsumer(req)
	if err == nil {
		t.Error("expected error on garbage SAMLResponse")
	}
}

// ---------------- Provider.New error paths ----------------

func TestNew_MissingPublicURL(t *testing.T) {
	_, err := newTestProvider(t, ProviderConfig{
		Name:           "x",
		IdPMetadataURL: "https://idp.example.com/metadata",
		SPCertPEM:      "cert", SPKeyPEM: "key",
	})
	if err == nil || !strings.Contains(err.Error(), "PublicURL") {
		t.Errorf("expected PublicURL error, got %v", err)
	}
}

func TestNew_MissingSPCertOrKey(t *testing.T) {
	_, err := newTestProvider(t, ProviderConfig{
		Name: "x", PublicURL: "https://sp.example.com",
		IdPMetadataURL: "https://idp.example.com/metadata",
	})
	if err == nil || !strings.Contains(err.Error(), "SP cert + key required") {
		t.Errorf("expected cert/key error, got %v", err)
	}
}

func TestNew_BadSPKeyPair(t *testing.T) {
	_, err := newTestProvider(t, ProviderConfig{
		Name: "x", PublicURL: "https://sp.example.com",
		SPCertPEM: "not a cert", SPKeyPEM: "not a key",
		IdPMetadataURL: "https://idp.example.com/metadata",
	})
	if err == nil {
		t.Error("expected error on bad cert/key PEM")
	}
}

func TestNew_NoIdPSource(t *testing.T) {
	_, _, spCertPEM, spKeyPEM := genRSACert(t, "sp.example.com")
	_, err := newTestProvider(t, ProviderConfig{
		Name:      "x",
		PublicURL: "https://sp.example.com",
		SPCertPEM: spCertPEM, SPKeyPEM: spKeyPEM,
	})
	if err == nil || !strings.Contains(err.Error(), "IdPMetadataURL or IdPMetadataXML") {
		t.Errorf("expected missing-metadata error, got %v", err)
	}
}

func TestNew_AcceptsInlineXML(t *testing.T) {
	idp := newFakeIdP(t, "alice@x.com", "Alice")
	// Fetch the IdP metadata via http so we have inline XML.
	resp, err := http.Get(idp.metadataURL())
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	body := make([]byte, 100*1024)
	n, _ := resp.Body.Read(body)
	metadataXML := string(body[:n])

	_, _, spCertPEM, spKeyPEM := genRSACert(t, "sp.example.com")
	p, err := newTestProvider(t, ProviderConfig{
		Name:      "x",
		PublicURL: "https://sp.example.com",
		SPCertPEM: spCertPEM, SPKeyPEM: spKeyPEM,
		IdPMetadataXML: metadataXML,
	})
	if err != nil {
		t.Fatalf("inline metadata: %v", err)
	}
	if p == nil {
		t.Error("New returned nil")
	}
}

func TestNew_BadIdPMetadataXMLErrors(t *testing.T) {
	_, _, spCertPEM, spKeyPEM := genRSACert(t, "sp.example.com")
	_, err := newTestProvider(t, ProviderConfig{
		Name:      "x",
		PublicURL: "https://sp.example.com",
		SPCertPEM: spCertPEM, SPKeyPEM: spKeyPEM,
		IdPMetadataXML: "not xml at all",
	})
	if err == nil {
		t.Error("expected error on bad IdP metadata XML")
	}
}

// ---------------- Registry ----------------

func TestRegistry_RegisterGetList(t *testing.T) {
	r := NewRegistry()
	if _, ok := r.Get("nothing"); ok {
		t.Error("Get on empty registry returned true")
	}
	// Stand up a real Provider so List can return its DisplayName.
	idp := newFakeIdP(t, "alice@example.com", "Alice")
	_, _, spCert, spKey := genRSACert(t, "sp.example.com")
	p, err := newTestProvider(t, ProviderConfig{
		Name: "okta", DisplayName: "Okta SSO",
		PublicURL: "https://sp.example.com",
		SPCertPEM: spCert, SPKeyPEM: spKey,
		IdPMetadataURL: idp.metadataURL(),
	})
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	r.Register(p)

	got, ok := r.Get("okta")
	if !ok || got == nil {
		t.Fatal("Get after Register returned nothing")
	}

	list := r.List()
	if len(list) != 1 || list[0].Name != "okta" || list[0].DisplayName != "Okta SSO" {
		t.Errorf("List: %+v", list)
	}
}

// ---------------- StartLogin ----------------

// StartLogin should write a 302 to the IdP's SSO URL.
func TestProvider_StartLogin_Redirects(t *testing.T) {
	idp := newFakeIdP(t, "alice@example.com", "Alice")
	_, _, spCert, spKey := genRSACert(t, "sp.example.com")
	p, err := newTestProvider(t, ProviderConfig{
		Name:      "test",
		PublicURL: "https://sp.example.com",
		SPCertPEM: spCert, SPKeyPEM: spKey,
		IdPMetadataURL: idp.metadataURL(),
	})
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	rr := httptest.NewRecorder()
	req := httptest.NewRequest("GET", "/api/auth/saml/test/start", nil)
	if err := p.StartLogin(rr, req, "relay-foo"); err != nil {
		t.Fatalf("StartLogin: %v", err)
	}
	if rr.Code != http.StatusFound {
		t.Errorf("status: %d", rr.Code)
	}
	loc := rr.Header().Get("Location")
	if !strings.HasPrefix(loc, idp.srv.URL) {
		t.Errorf("Location not at IdP: %q", loc)
	}
	if !strings.Contains(loc, "SAMLRequest=") {
		t.Errorf("Location missing SAMLRequest: %q", loc)
	}
}
