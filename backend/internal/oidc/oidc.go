// Package oidc is a minimal OpenID Connect client implementation.
// Stdlib-only — no go-oidc / oauth2 dependencies, so the binary stays small
// and air-gapped builds work. Tested against Keycloak, Authentik, Casdoor,
// Auth0, and Google.
package oidc

import (
	"context"
	"crypto/rand"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"time"
)

// ProviderConfig is loaded from env vars at startup.
type ProviderConfig struct {
	Name         string // short id used in the URL: /api/auth/oidc/{name}/start
	DisplayName  string // human label for the login button
	Issuer       string // e.g. https://auth.example.com/realms/forged
	ClientID     string
	ClientSecret string
	Scopes       []string // defaults to ["openid","profile","email"]
}

// Discovered holds the issuer's well-known endpoints.
type Discovered struct {
	Issuer      string `json:"issuer"`
	AuthURL     string `json:"authorization_endpoint"`
	TokenURL    string `json:"token_endpoint"`
	UserinfoURL string `json:"userinfo_endpoint"`
	JwksURL     string `json:"jwks_uri"`
}

// Provider is a configured + discovered OIDC provider, ready to issue logins.
type Provider struct {
	Config   ProviderConfig
	Discover Discovered
	http     *http.Client
}

func New(cfg ProviderConfig) (*Provider, error) {
	if cfg.ClientID == "" || cfg.Issuer == "" {
		return nil, errors.New("oidc: ClientID + Issuer required")
	}
	if len(cfg.Scopes) == 0 {
		cfg.Scopes = []string{"openid", "profile", "email"}
	}
	httpc := &http.Client{Timeout: 15 * time.Second}
	disc, err := discover(httpc, strings.TrimRight(cfg.Issuer, "/"))
	if err != nil {
		return nil, fmt.Errorf("oidc discover %s: %w", cfg.Issuer, err)
	}
	return &Provider{Config: cfg, Discover: disc, http: httpc}, nil
}

func discover(c *http.Client, issuer string) (Discovered, error) {
	var d Discovered
	resp, err := c.Get(issuer + "/.well-known/openid-configuration")
	if err != nil {
		return d, err
	}
	defer resp.Body.Close()
	if resp.StatusCode >= 400 {
		body, _ := io.ReadAll(resp.Body)
		return d, fmt.Errorf("HTTP %d: %s", resp.StatusCode, string(body))
	}
	if err := json.NewDecoder(resp.Body).Decode(&d); err != nil {
		return d, err
	}
	if d.AuthURL == "" || d.TokenURL == "" || d.UserinfoURL == "" {
		return d, errors.New("incomplete discovery doc")
	}
	return d, nil
}

// AuthURL builds the Authorization URL the browser should be redirected to.
// Caller persists `state` in a short-lived cookie + verifies on callback.
func (p *Provider) AuthURL(redirectURI, state string) string {
	q := url.Values{}
	q.Set("response_type", "code")
	q.Set("client_id", p.Config.ClientID)
	q.Set("redirect_uri", redirectURI)
	q.Set("scope", strings.Join(p.Config.Scopes, " "))
	q.Set("state", state)
	return p.Discover.AuthURL + "?" + q.Encode()
}

type tokenResponse struct {
	AccessToken string `json:"access_token"`
	TokenType   string `json:"token_type"`
	IDToken     string `json:"id_token"`
	Error       string `json:"error"`
	ErrorDesc   string `json:"error_description"`
}

// Userinfo is the parsed UserInfo response. The actual fields available depend
// on what scopes the IdP is configured to release.
type Userinfo struct {
	Sub               string `json:"sub"`
	Email             string `json:"email"`
	EmailVerified     bool   `json:"email_verified"`
	PreferredUsername string `json:"preferred_username"`
	Name              string `json:"name"`
}

// Exchange swaps the auth code for tokens and fetches userinfo.
func (p *Provider) Exchange(ctx context.Context, code, redirectURI string) (*Userinfo, error) {
	form := url.Values{}
	form.Set("grant_type", "authorization_code")
	form.Set("code", code)
	form.Set("redirect_uri", redirectURI)
	form.Set("client_id", p.Config.ClientID)
	if p.Config.ClientSecret != "" {
		form.Set("client_secret", p.Config.ClientSecret)
	}
	req, err := http.NewRequestWithContext(ctx, "POST", p.Discover.TokenURL, strings.NewReader(form.Encode()))
	if err != nil {
		return nil, err
	}
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	req.Header.Set("Accept", "application/json")
	resp, err := p.http.Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	body, _ := io.ReadAll(resp.Body)
	var tr tokenResponse
	if err := json.Unmarshal(body, &tr); err != nil {
		return nil, fmt.Errorf("token decode (HTTP %d): %w body=%s", resp.StatusCode, err, truncate(string(body), 200))
	}
	if tr.Error != "" {
		return nil, fmt.Errorf("token endpoint: %s — %s", tr.Error, tr.ErrorDesc)
	}
	if tr.AccessToken == "" {
		return nil, fmt.Errorf("no access_token in response (HTTP %d)", resp.StatusCode)
	}

	uReq, err := http.NewRequestWithContext(ctx, "GET", p.Discover.UserinfoURL, nil)
	if err != nil {
		return nil, err
	}
	uReq.Header.Set("Authorization", "Bearer "+tr.AccessToken)
	uReq.Header.Set("Accept", "application/json")
	uResp, err := p.http.Do(uReq)
	if err != nil {
		return nil, err
	}
	defer uResp.Body.Close()
	uBody, _ := io.ReadAll(uResp.Body)
	if uResp.StatusCode >= 400 {
		return nil, fmt.Errorf("userinfo HTTP %d: %s", uResp.StatusCode, truncate(string(uBody), 200))
	}
	var ui Userinfo
	if err := json.Unmarshal(uBody, &ui); err != nil {
		return nil, fmt.Errorf("userinfo decode: %w body=%s", err, truncate(string(uBody), 200))
	}
	if ui.Sub == "" {
		return nil, errors.New("userinfo missing sub claim")
	}
	return &ui, nil
}

// Registry holds all configured providers, keyed by name.
type Registry struct {
	mu        sync.RWMutex
	providers map[string]*Provider
}

func NewRegistry() *Registry { return &Registry{providers: map[string]*Provider{}} }

func (r *Registry) Register(p *Provider) {
	r.mu.Lock()
	r.providers[p.Config.Name] = p
	r.mu.Unlock()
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

func (r *Registry) Get(name string) (*Provider, bool) {
	r.mu.RLock()
	defer r.mu.RUnlock()
	p, ok := r.providers[name]
	return p, ok
}

// List returns the configured providers in a stable order suitable for the
// login page's SSO button list. Each entry has only the safe-to-expose fields.
type ProviderInfo struct {
	Name        string `json:"name"`
	DisplayName string `json:"display_name"`
}

func (r *Registry) List() []ProviderInfo {
	r.mu.RLock()
	defer r.mu.RUnlock()
	out := make([]ProviderInfo, 0, len(r.providers))
	for _, p := range r.providers {
		dn := p.Config.DisplayName
		if dn == "" {
			dn = p.Config.Name
		}
		out = append(out, ProviderInfo{Name: p.Config.Name, DisplayName: dn})
	}
	return out
}

// NewState generates a random opaque CSRF state token.
func NewState() string {
	b := make([]byte, 24)
	_, _ = rand.Read(b)
	return base64.RawURLEncoding.EncodeToString(b)
}

func truncate(s string, n int) string {
	if len(s) <= n {
		return s
	}
	return s[:n] + "…"
}
