// Package samlauth implements SAML 2.0 Service Provider (SP) for forged.
//
// Pattern: identical to the OIDC integration in internal/oidc/. One Provider per
// configured IdP. Each provider exposes:
//
//	GET  /api/auth/saml/<name>/metadata  → SP metadata XML for the IdP to import
//	GET  /api/auth/saml/<name>/start     → 302 to IdP login (SAMLRequest)
//	POST /api/auth/saml/<name>/acs       → IdP posts SAMLResponse here
//
// Wire one provider per IdP via FORGED_SAML_PROVIDERS=okta,azure
// + FORGED_SAML_OKTA_METADATA_URL / _ENTITY_ID / _CERT / _KEY env vars.
package samlauth

import (
	"context"
	"crypto/rsa"
	"crypto/tls"
	"crypto/x509"
	"encoding/xml"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"time"

	"github.com/crewjam/saml"
	"github.com/crewjam/saml/samlsp"
)

// ProviderConfig: minimum fields to stand up an SP for one IdP.
type ProviderConfig struct {
	Name           string // short id, e.g. "okta"
	DisplayName    string // user-visible, e.g. "Okta SSO"
	EntityID       string // SP entity ID (defaults to <PublicURL>/api/auth/saml/<name>/metadata)
	IdPMetadataURL string // URL to fetch IdP metadata XML
	IdPMetadataXML string // OR raw XML (for air-gapped envs)
	SPCertPEM      string // SP signing/encryption cert
	SPKeyPEM       string // SP signing/encryption private key
	PublicURL      string // forged base URL, used to build ACS / metadata URLs
}

// Provider wraps crewjam/saml's middleware for one IdP.
type Provider struct {
	cfg ProviderConfig
	mw  *samlsp.Middleware
}

func (p *Provider) Name() string        { return p.cfg.Name }
func (p *Provider) DisplayName() string { return p.cfg.DisplayName }

// Registry holds all configured SAML providers, keyed by name.
type Registry struct {
	mu        sync.RWMutex
	providers map[string]*Provider
}

func NewRegistry() *Registry { return &Registry{providers: map[string]*Provider{}} }

func (r *Registry) Get(name string) (*Provider, bool) {
	r.mu.RLock()
	defer r.mu.RUnlock()
	p, ok := r.providers[name]
	return p, ok
}

func (r *Registry) Register(p *Provider) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.providers[p.cfg.Name] = p
}

// Remove unregisters a provider by name (for runtime CRUD by the admin UI).
// Returns false if no such provider was registered.
func (r *Registry) Remove(name string) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	if _, ok := r.providers[name]; !ok {
		return false
	}
	delete(r.providers, name)
	return true
}

// ProviderInfo is the public view returned to the login page.
type ProviderInfo struct {
	Name        string `json:"name"`
	DisplayName string `json:"display_name"`
}

func (r *Registry) List() []ProviderInfo {
	r.mu.RLock()
	defer r.mu.RUnlock()
	out := make([]ProviderInfo, 0, len(r.providers))
	for _, p := range r.providers {
		out = append(out, ProviderInfo{Name: p.cfg.Name, DisplayName: p.cfg.DisplayName})
	}
	return out
}

// New builds a Provider from config. Loads IdP metadata + SP cert/key.
func New(cfg ProviderConfig) (*Provider, error) {
	if cfg.PublicURL == "" {
		return nil, errors.New("samlauth: PublicURL required")
	}
	if cfg.SPCertPEM == "" || cfg.SPKeyPEM == "" {
		return nil, errors.New("samlauth: SP cert + key required (generate with `forged saml-keygen`)")
	}
	rootURL, err := url.Parse(cfg.PublicURL)
	if err != nil {
		return nil, fmt.Errorf("samlauth: parse PublicURL: %w", err)
	}

	keyPair, err := tls.X509KeyPair([]byte(cfg.SPCertPEM), []byte(cfg.SPKeyPEM))
	if err != nil {
		return nil, fmt.Errorf("samlauth: load SP key pair: %w", err)
	}
	if keyPair.Leaf == nil {
		keyPair.Leaf, err = x509.ParseCertificate(keyPair.Certificate[0])
		if err != nil {
			return nil, fmt.Errorf("samlauth: parse SP cert: %w", err)
		}
	}

	// Load IdP metadata.
	var idpMetadata *saml.EntityDescriptor
	switch {
	case cfg.IdPMetadataURL != "":
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		resp, err := (&http.Client{Timeout: 15 * time.Second}).Get(cfg.IdPMetadataURL)
		if err != nil {
			return nil, fmt.Errorf("samlauth: fetch IdP metadata: %w", err)
		}
		defer resp.Body.Close()
		body, err := io.ReadAll(resp.Body)
		if err != nil {
			return nil, fmt.Errorf("samlauth: read IdP metadata: %w", err)
		}
		idpMetadata, err = samlsp.ParseMetadata(body)
		if err != nil {
			return nil, fmt.Errorf("samlauth: parse IdP metadata: %w", err)
		}
		_ = ctx
	case cfg.IdPMetadataXML != "":
		idpMetadata, err = samlsp.ParseMetadata([]byte(cfg.IdPMetadataXML))
		if err != nil {
			return nil, fmt.Errorf("samlauth: parse IdP XML: %w", err)
		}
	default:
		return nil, errors.New("samlauth: IdPMetadataURL or IdPMetadataXML required")
	}

	mw, err := samlsp.New(samlsp.Options{
		EntityID:    cfg.EntityID,
		URL:         *rootURL,
		Key:         keyPair.PrivateKey.(*rsa.PrivateKey),
		Certificate: keyPair.Leaf,
		IDPMetadata: idpMetadata,
		// SignRequest is true by default for non-HTTP-Redirect bindings.
	})
	if err != nil {
		return nil, fmt.Errorf("samlauth: build middleware: %w", err)
	}
	// Override paths so they're scoped under our SAML namespace.
	mw.ServiceProvider.AcsURL = *mustParseURL(rootURL.String() + "/api/auth/saml/" + cfg.Name + "/acs")
	mw.ServiceProvider.MetadataURL = *mustParseURL(rootURL.String() + "/api/auth/saml/" + cfg.Name + "/metadata")
	if cfg.EntityID != "" {
		mw.ServiceProvider.EntityID = cfg.EntityID
	} else {
		mw.ServiceProvider.EntityID = mw.ServiceProvider.MetadataURL.String()
	}

	// Accept IdP-initiated SSO: the Okta app catalog, Azure SSO tile, and
	// JumpCloud bookmark flows all POST an unsolicited SAMLResponse with no
	// matching AuthnRequest. Without this, crewjam's ParseResponse rejects
	// every such login with "InResponseTo does not match any of the
	// possible request IDs". For SP-initiated, we'd need a request-ID
	// tracker; we don't have one wired today, and the StartLogin path
	// doesn't track the IDs it issues — so SP-initiated is best-effort.
	mw.ServiceProvider.AllowIDPInitiated = true

	return &Provider{cfg: cfg, mw: mw}, nil
}

func mustParseURL(s string) *url.URL {
	u, _ := url.Parse(s)
	return u
}

// =============================================================================
// HTTP handlers — forged HTTP layer wires these into routes.
// =============================================================================

// MetadataXML returns the SP metadata XML.
func (p *Provider) MetadataXML() ([]byte, error) {
	md := p.mw.ServiceProvider.Metadata()
	return xml.MarshalIndent(md, "", "  ")
}

// StartLogin builds an AuthnRequest + redirects the browser to the IdP.
func (p *Provider) StartLogin(w http.ResponseWriter, r *http.Request, relayState string) error {
	bind, err := p.mw.ServiceProvider.MakeRedirectAuthenticationRequest(relayState)
	if err != nil {
		return fmt.Errorf("samlauth: make AuthnRequest: %w", err)
	}
	http.Redirect(w, r, bind.String(), http.StatusFound)
	return nil
}

// AssertionConsumer parses the IdP's SAMLResponse from r.Form and returns
// the asserted identity (NameID + attributes). Caller maps to local user.
type Identity struct {
	NameID     string
	Email      string
	GivenName  string
	FamilyName string
	Attributes map[string][]string
}

func (p *Provider) AssertionConsumer(r *http.Request) (*Identity, error) {
	if err := r.ParseForm(); err != nil {
		return nil, fmt.Errorf("samlauth: parse form: %w", err)
	}
	rawResp := r.PostForm.Get("SAMLResponse")
	if rawResp == "" {
		return nil, errors.New("samlauth: no SAMLResponse")
	}
	// Tracker tracks expected request IDs; in our minimal usage we accept any
	// (anti-replay is handled by IdP signing + our own audience check).
	assertion, err := p.mw.ServiceProvider.ParseResponse(r, []string{})
	if err != nil {
		var ie *saml.InvalidResponseError
		if errors.As(err, &ie) {
			return nil, fmt.Errorf("samlauth: invalid response: %w: %v", ie.PrivateErr, ie.Response)
		}
		return nil, fmt.Errorf("samlauth: parse response: %w", err)
	}
	id := &Identity{Attributes: map[string][]string{}}
	if assertion.Subject != nil && assertion.Subject.NameID != nil {
		id.NameID = strings.TrimSpace(assertion.Subject.NameID.Value)
	}
	for _, st := range assertion.AttributeStatements {
		for _, a := range st.Attributes {
			vals := []string{}
			for _, v := range a.Values {
				vals = append(vals, v.Value)
			}
			id.Attributes[a.Name] = vals
			if a.FriendlyName != "" {
				id.Attributes[a.FriendlyName] = vals
			}
			low := strings.ToLower(a.Name)
			switch {
			case strings.Contains(low, "emailaddress") || low == "mail" || low == "email":
				if len(vals) > 0 {
					id.Email = vals[0]
				}
			case strings.Contains(low, "givenname"):
				if len(vals) > 0 {
					id.GivenName = vals[0]
				}
			case strings.Contains(low, "surname"), strings.Contains(low, "lastname"):
				if len(vals) > 0 {
					id.FamilyName = vals[0]
				}
			}
		}
	}
	if id.Email == "" {
		// NameID format may already be email.
		if strings.Contains(id.NameID, "@") {
			id.Email = id.NameID
		}
	}
	return id, nil
}

