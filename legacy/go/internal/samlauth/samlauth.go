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

	"github.com/fengwenxuan/forged/internal/store"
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
	cfg   ProviderConfig
	mw    *samlsp.Middleware
	state *store.Store
}

// A user may spend up to ten minutes on the IdP login page.
const pendingRequestTTL = 10 * time.Minute

func (p *Provider) Name() string        { return p.cfg.Name }
func (p *Provider) DisplayName() string { return p.cfg.DisplayName }
func (p *Provider) Issuer() string      { return p.mw.ServiceProvider.IDPMetadata.EntityID }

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
func New(cfg ProviderConfig, state *store.Store) (*Provider, error) {
	return NewWithContext(context.Background(), cfg, state)
}

func NewWithContext(parent context.Context, cfg ProviderConfig, state *store.Store) (*Provider, error) {
	if state == nil {
		return nil, errors.New("samlauth: login state store required")
	}
	if cfg.PublicURL == "" {
		return nil, errors.New("samlauth: PublicURL required")
	}
	if cfg.SPCertPEM == "" || cfg.SPKeyPEM == "" {
		return nil, errors.New("samlauth: SP cert + key required (generate with `forged saml-keygen`)")
	}
	rootURL, err := url.Parse(strings.TrimRight(cfg.PublicURL, "/"))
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
	spKey, ok := keyPair.PrivateKey.(*rsa.PrivateKey)
	if !ok {
		return nil, fmt.Errorf("samlauth: SP key must be RSA, got %T", keyPair.PrivateKey)
	}

	// Load IdP metadata.
	var idpMetadata *saml.EntityDescriptor
	switch {
	case cfg.IdPMetadataURL != "":
		ctx, cancel := context.WithTimeout(parent, 15*time.Second)
		defer cancel()
		req, err := http.NewRequestWithContext(ctx, http.MethodGet, cfg.IdPMetadataURL, nil)
		if err != nil {
			return nil, fmt.Errorf("samlauth: build IdP metadata request: %w", err)
		}
		resp, err := http.DefaultClient.Do(req)
		if err != nil {
			return nil, fmt.Errorf("samlauth: fetch IdP metadata: %w", err)
		}
		defer resp.Body.Close()
		if resp.StatusCode != http.StatusOK {
			return nil, fmt.Errorf("samlauth: fetch IdP metadata: HTTP %d", resp.StatusCode)
		}
		body, err := io.ReadAll(io.LimitReader(resp.Body, 4<<20))
		if err != nil {
			return nil, fmt.Errorf("samlauth: read IdP metadata: %w", err)
		}
		idpMetadata, err = samlsp.ParseMetadata(body)
		if err != nil {
			return nil, fmt.Errorf("samlauth: parse IdP metadata: %w", err)
		}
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
		Key:         spKey,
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

	// Ask the IdP for its configured NameID format instead of crewjam's
	// default "transient". A transient NameID is a fresh random value per
	// login, which would break identity linking (every login would look like
	// a brand-new external account).
	mw.ServiceProvider.AuthnNameIDFormat = saml.UnspecifiedNameIDFormat

	// Accept IdP-initiated SSO: the Okta app catalog, Azure SSO tile, and
	// JumpCloud bookmark flows all POST an unsolicited SAMLResponse with no
	// matching AuthnRequest. crewjam skips its own InResponseTo check in this
	// mode, so AssertionConsumer enforces it instead: a non-empty
	// InResponseTo must match an AuthnRequest this provider issued (consumed
	// on use), and every assertion ID is accepted only once.
	mw.ServiceProvider.AllowIDPInitiated = true

	return &Provider{cfg: cfg, mw: mw, state: state}, nil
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

// StartLogin builds an AuthnRequest, remembers its ID together with the local
// path to land on after login, and redirects the browser to the IdP. returnTo
// must be a local path; anything else is replaced by DefaultReturnPath.
func (p *Provider) StartLogin(w http.ResponseWriter, r *http.Request, returnTo string) error {
	location, err := p.start(r.Context(), store.SAMLRequestState{ReturnTo: SafeReturnPath(returnTo)})
	if err != nil {
		return err
	}
	http.Redirect(w, r, location, http.StatusFound)
	return nil
}

func (p *Provider) StartLink(ctx context.Context, token string) (string, error) {
	return p.start(ctx, store.SAMLRequestState{LinkToken: token})
}

func (p *Provider) start(ctx context.Context, state store.SAMLRequestState) (string, error) {
	sp := &p.mw.ServiceProvider
	req, err := sp.MakeAuthenticationRequest(sp.GetSSOBindingLocation(saml.HTTPRedirectBinding),
		saml.HTTPRedirectBinding, saml.HTTPPostBinding)
	if err != nil {
		return "", fmt.Errorf("samlauth: make AuthnRequest: %w", err)
	}
	// The SAML binding spec caps RelayState at 80 bytes, so the return path
	// is kept server-side, keyed by the request ID, instead of round-tripped.
	bind, err := req.Redirect("", sp)
	if err != nil {
		return "", fmt.Errorf("samlauth: encode AuthnRequest: %w", err)
	}
	if err := p.state.SaveSAMLRequest(ctx, p.Name(), req.ID, state, time.Now().Add(pendingRequestTTL)); err != nil {
		return "", fmt.Errorf("samlauth: store AuthnRequest: %w", err)
	}
	return bind.String(), nil
}

// Identity is the asserted identity (NameID + attributes) extracted from a
// validated SAMLResponse. Caller maps it to a local user.
type Identity struct {
	NameID     string
	Email      string
	GivenName  string
	FamilyName string
	Attributes map[string][]string
	// ReturnTo is the local path to redirect to after login: the path
	// recorded by StartLogin for SP-initiated logins, or the sanitized
	// RelayState for IdP-initiated ones.
	ReturnTo string
	// LinkToken is populated only from an SP request saved by StartLink.
	LinkToken string
}

// DefaultReturnPath is where users land when no (safe) return path is known.
const DefaultReturnPath = "/repos"

// SafeReturnPath returns p if it is a same-origin absolute path, otherwise
// DefaultReturnPath. Rejects scheme-relative ("//evil.example") and
// backslash ("/\evil.example", which browsers normalise to "//") forms.
func SafeReturnPath(p string) string {
	if p == "" || p[0] != '/' || strings.HasPrefix(p, "//") || strings.ContainsAny(p, "\\\r\n") {
		return DefaultReturnPath
	}
	return p
}

// AssertionConsumer validates the IdP's SAMLResponse posted in r and returns
// the asserted identity. crewjam validates signature, issuer, destination,
// recipient, audience and the validity window; on top of that this enforces
// that a non-empty InResponseTo answers a pending AuthnRequest and that an
// assertion is never accepted twice.
func (p *Provider) AssertionConsumer(r *http.Request) (*Identity, error) {
	if err := r.ParseForm(); err != nil {
		return nil, fmt.Errorf("samlauth: parse form: %w", err)
	}
	rawResp := r.PostForm.Get("SAMLResponse")
	if rawResp == "" {
		return nil, errors.New("samlauth: no SAMLResponse")
	}
	assertion, err := p.mw.ServiceProvider.ParseResponse(r, nil)
	if err != nil {
		// InvalidResponseError.Error() is deliberately opaque; surface the
		// private reason for logs, but never the raw response XML.
		var ie *saml.InvalidResponseError
		if errors.As(err, &ie) && ie.PrivateErr != nil {
			return nil, fmt.Errorf("samlauth: invalid response: %w", ie.PrivateErr)
		}
		return nil, fmt.Errorf("samlauth: parse response: %w", err)
	}
	if assertion.ID == "" {
		return nil, errors.New("samlauth: assertion has no ID")
	}

	now := time.Now()
	id := &Identity{Attributes: map[string][]string{}}
	inResponseTo := ""
	if assertion.Subject != nil {
		for _, sc := range assertion.Subject.SubjectConfirmations {
			if sc.SubjectConfirmationData != nil && sc.SubjectConfirmationData.InResponseTo != "" {
				inResponseTo = sc.SubjectConfirmationData.InResponseTo
				break
			}
		}
	}
	expires := now.Add(pendingRequestTTL)
	if assertion.Conditions != nil && !assertion.Conditions.NotOnOrAfter.IsZero() {
		end := assertion.Conditions.NotOnOrAfter.Add(saml.MaxClockSkew)
		if end.After(expires) {
			expires = end
		}
	}
	state, err := p.state.ConsumeSAMLAssertion(r.Context(), p.Name(), assertion.ID, inResponseTo, now, expires)
	if err != nil {
		return nil, fmt.Errorf("samlauth: consume assertion: %w", err)
	}
	if inResponseTo == "" {
		state.ReturnTo = r.PostForm.Get("RelayState")
	}
	id.ReturnTo = SafeReturnPath(state.ReturnTo)
	id.LinkToken = state.LinkToken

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
			if len(vals) == 0 {
				continue
			}
			switch classifyAttribute(a.Name, a.FriendlyName) {
			case attrEmail:
				id.Email = vals[0]
			case attrGivenName:
				id.GivenName = vals[0]
			case attrFamilyName:
				id.FamilyName = vals[0]
			}
		}
	}
	if id.Email == "" {
		// NameID format may already be email.
		if strings.Contains(id.NameID, "@") {
			id.Email = id.NameID
		}
	}
	if assertion.Subject != nil && assertion.Subject.NameID != nil &&
		assertion.Subject.NameID.Format == string(saml.TransientNameIDFormat) {
		return nil, errors.New("samlauth: configure the IdP to issue a non-transient NameID")
	}
	return id, nil
}

type attrKind int

const (
	attrOther attrKind = iota
	attrEmail
	attrGivenName
	attrFamilyName
)

// classifyAttribute maps the attribute naming schemes IdPs actually use to
// the fields forged cares about: Azure/ADFS claim URIs (".../emailaddress",
// ".../givenname", ".../surname"), Okta/Google-style short names ("email",
// "firstName", "lastName"), and the X.500/LDAP OIDs Shibboleth, Keycloak and
// crewjam emit (urn:oid:0.9.2342.19200300.100.1.3 = mail, 2.5.4.42 =
// givenName, 2.5.4.4 = sn), which carry the readable form only in
// FriendlyName.
func classifyAttribute(name, friendlyName string) attrKind {
	for _, n := range []string{name, friendlyName} {
		low := strings.ToLower(strings.TrimSpace(n))
		switch {
		case low == "":
			continue
		case low == "mail" || low == "email" || strings.HasSuffix(low, "/emailaddress") ||
			low == "emailaddress" || low == "urn:oid:0.9.2342.19200300.100.1.3":
			return attrEmail
		case low == "givenname" || low == "firstname" || low == "first_name" ||
			strings.HasSuffix(low, "/givenname") || low == "urn:oid:2.5.4.42":
			return attrGivenName
		case low == "sn" || low == "surname" || low == "lastname" || low == "last_name" ||
			strings.HasSuffix(low, "/surname") || low == "urn:oid:2.5.4.4":
			return attrFamilyName
		}
	}
	return attrOther
}
