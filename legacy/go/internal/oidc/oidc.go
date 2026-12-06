// Package oidc is a minimal OpenID Connect client implementation.
// Stdlib-only — no go-oidc / oauth2 dependencies, so the binary stays small
// and air-gapped builds work. Tested against Keycloak, Authentik, Casdoor,
// Auth0, and Google.
//
// The flow is the Authorization Code flow with PKCE (S256) and a nonce. The
// ID token returned by the token endpoint is verified against the issuer's
// JWKS (signature, iss, aud/azp, exp/nbf, nonce) before any claim is
// trusted; the UserInfo response, when available, is merged on top only if
// its `sub` matches the verified ID token.
package oidc

import (
	"context"
	"crypto"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	_ "crypto/sha512" // registers SHA-384/512 for RS384/RS512/ES384
	"crypto/subtle"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math/big"
	"net/http"
	"net/url"
	"slices"
	"sort"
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
	Issuer           string   `json:"issuer"`
	AuthURL          string   `json:"authorization_endpoint"`
	TokenURL         string   `json:"token_endpoint"`
	UserinfoURL      string   `json:"userinfo_endpoint"`
	JwksURL          string   `json:"jwks_uri"`
	TokenAuthMethods []string `json:"token_endpoint_auth_methods_supported"`
}

// clockSkew is the leeway applied to exp / nbf / iat.
const clockSkew = time.Minute

// maxBody bounds every response read from the IdP.
const maxBody = 1 << 20

// Provider is a configured + discovered OIDC provider, ready to issue logins.
type Provider struct {
	Config         ProviderConfig
	Discover       Discovered
	http           *http.Client
	now            func() time.Time
	tokenAuthBasic bool

	keysMu sync.Mutex
	keys   map[string]crypto.PublicKey // kid → key; "" holds keys without kid
}

func New(cfg ProviderConfig) (*Provider, error) {
	return NewWithContext(context.Background(), cfg)
}

func NewWithContext(ctx context.Context, cfg ProviderConfig) (*Provider, error) {
	if cfg.ClientID == "" || cfg.Issuer == "" {
		return nil, errors.New("oidc: ClientID + Issuer required")
	}
	if len(cfg.Scopes) == 0 {
		cfg.Scopes = []string{"openid", "profile", "email"}
	}
	httpc := &http.Client{Timeout: 15 * time.Second}
	disc, err := discover(ctx, httpc, strings.TrimRight(cfg.Issuer, "/"))
	if err != nil {
		return nil, fmt.Errorf("oidc discover %s: %w", cfg.Issuer, err)
	}
	var basic bool
	if cfg.ClientSecret != "" {
		// OIDC Discovery defaults to client_secret_basic when the field is omitted.
		basic = len(disc.TokenAuthMethods) == 0 || slices.Contains(disc.TokenAuthMethods, "client_secret_basic")
		if !basic && !slices.Contains(disc.TokenAuthMethods, "client_secret_post") {
			return nil, errors.New("oidc: token endpoint does not support client_secret_basic or client_secret_post")
		}
	}
	return &Provider{Config: cfg, Discover: disc, http: httpc, now: time.Now, tokenAuthBasic: basic}, nil
}

func discover(ctx context.Context, c *http.Client, issuer string) (Discovered, error) {
	var d Discovered
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, issuer+"/.well-known/openid-configuration", nil)
	if err != nil {
		return d, err
	}
	resp, err := c.Do(request)
	if err != nil {
		return d, err
	}
	defer resp.Body.Close()
	if resp.StatusCode >= 400 {
		body, _ := io.ReadAll(io.LimitReader(resp.Body, 512))
		return d, fmt.Errorf("HTTP %d: %s", resp.StatusCode, string(body))
	}
	if err := json.NewDecoder(io.LimitReader(resp.Body, maxBody)).Decode(&d); err != nil {
		return d, err
	}
	if d.AuthURL == "" || d.TokenURL == "" || d.JwksURL == "" {
		return d, errors.New("incomplete discovery doc (need authorization_endpoint, token_endpoint, jwks_uri)")
	}
	for _, address := range []string{d.AuthURL, d.TokenURL, d.JwksURL, d.UserinfoURL} {
		if address == "" {
			continue
		}
		endpoint, err := url.Parse(address)
		if err != nil || endpoint.Hostname() == "" || endpoint.User != nil || endpoint.Fragment != "" ||
			(endpoint.Scheme != "https" && endpoint.Scheme != "http") {
			return d, errors.New("discovery endpoints must be absolute HTTP or HTTPS URLs")
		}
	}
	// OIDC Discovery §4.3: the issuer in the document MUST match the URL
	// it was fetched from, otherwise a compromised or misconfigured
	// discovery endpoint could vouch for another issuer's tokens.
	if strings.TrimRight(d.Issuer, "/") != issuer {
		return d, fmt.Errorf("discovery issuer %q does not match configured issuer %q", d.Issuer, issuer)
	}
	return d, nil
}

// AuthRequest holds the per-login secrets generated at /start. The caller
// persists them (short-lived HttpOnly cookie) and hands them back to
// Exchange on callback.
type AuthRequest struct {
	State        string // CSRF binding between /start and /callback
	Nonce        string // replay binding between the request and the ID token
	CodeVerifier string // PKCE (RFC 7636) secret; its S256 hash goes to the IdP
}

// NewAuthRequest generates fresh random state, nonce and PKCE verifier.
func NewAuthRequest() AuthRequest {
	return AuthRequest{State: NewState(), Nonce: NewState(), CodeVerifier: NewState() + NewState()}
}

// Encode serializes the request for a cookie value. All parts are base64url,
// so "." is a safe separator.
func (a AuthRequest) Encode() string {
	return a.State + "." + a.Nonce + "." + a.CodeVerifier
}

// DecodeAuthRequest parses a value produced by Encode.
func DecodeAuthRequest(s string) (AuthRequest, bool) {
	parts := strings.Split(s, ".")
	if len(parts) != 3 || parts[0] == "" || parts[1] == "" || parts[2] == "" {
		return AuthRequest{}, false
	}
	return AuthRequest{State: parts[0], Nonce: parts[1], CodeVerifier: parts[2]}, true
}

// StateMatches compares the callback's state with the stored one in
// constant time.
func (a AuthRequest) StateMatches(state string) bool {
	return state != "" && subtle.ConstantTimeCompare([]byte(a.State), []byte(state)) == 1
}

func pkceChallenge(verifier string) string {
	sum := sha256.Sum256([]byte(verifier))
	return base64.RawURLEncoding.EncodeToString(sum[:])
}

// AuthURL builds the Authorization URL the browser should be redirected to.
func (p *Provider) AuthURL(redirectURI string, ar AuthRequest) string {
	q := url.Values{}
	q.Set("response_type", "code")
	q.Set("client_id", p.Config.ClientID)
	q.Set("redirect_uri", redirectURI)
	q.Set("scope", strings.Join(p.Config.Scopes, " "))
	q.Set("state", ar.State)
	q.Set("nonce", ar.Nonce)
	q.Set("code_challenge", pkceChallenge(ar.CodeVerifier))
	q.Set("code_challenge_method", "S256")
	sep := "?"
	if strings.Contains(p.Discover.AuthURL, "?") {
		sep = "&"
	}
	return p.Discover.AuthURL + sep + q.Encode()
}

type tokenResponse struct {
	AccessToken string `json:"access_token"`
	TokenType   string `json:"token_type"`
	IDToken     string `json:"id_token"`
	Error       string `json:"error"`
	ErrorDesc   string `json:"error_description"`
}

// Userinfo is the verified identity of the user. Fields come from the ID
// token, overlaid with the UserInfo endpoint response when the IdP has one.
type Userinfo struct {
	Sub               string `json:"sub"`
	Email             string `json:"email"`
	EmailVerified     bool   `json:"email_verified"`
	PreferredUsername string `json:"preferred_username"`
	Name              string `json:"name"`
}

// claimSet is the subset of ID token / UserInfo claims forged reads.
// email_verified is raw because some IdPs (AWS Cognito, older ADFS) send
// the string "true" instead of a JSON boolean.
type claimSet struct {
	Iss               string          `json:"iss"`
	Sub               string          `json:"sub"`
	Aud               audience        `json:"aud"`
	Azp               string          `json:"azp"`
	Exp               *json.Number    `json:"exp"`
	Nbf               *json.Number    `json:"nbf"`
	Iat               *json.Number    `json:"iat"`
	Nonce             string          `json:"nonce"`
	Email             string          `json:"email"`
	EmailVerified     json.RawMessage `json:"email_verified"`
	PreferredUsername string          `json:"preferred_username"`
	Name              string          `json:"name"`
}

func (c claimSet) emailVerified() bool {
	v := strings.Trim(strings.TrimSpace(string(c.EmailVerified)), `"`)
	return strings.EqualFold(v, "true")
}

// audience accepts both the string and array forms of `aud`.
type audience []string

func (a *audience) UnmarshalJSON(b []byte) error {
	var one string
	if err := json.Unmarshal(b, &one); err == nil {
		*a = audience{one}
		return nil
	}
	var many []string
	if err := json.Unmarshal(b, &many); err != nil {
		return fmt.Errorf("aud: %w", err)
	}
	*a = many
	return nil
}

// Exchange swaps the auth code for tokens, verifies the ID token against the
// AuthRequest that started the flow, and returns the user's identity.
func (p *Provider) Exchange(ctx context.Context, code, redirectURI string, ar AuthRequest) (*Userinfo, error) {
	form := url.Values{}
	form.Set("grant_type", "authorization_code")
	form.Set("code", code)
	form.Set("redirect_uri", redirectURI)
	form.Set("code_verifier", ar.CodeVerifier)
	if !p.tokenAuthBasic {
		form.Set("client_id", p.Config.ClientID)
		if p.Config.ClientSecret != "" {
			form.Set("client_secret", p.Config.ClientSecret)
		}
	}
	req, err := http.NewRequestWithContext(ctx, "POST", p.Discover.TokenURL, strings.NewReader(form.Encode()))
	if err != nil {
		return nil, err
	}
	if p.tokenAuthBasic {
		req.SetBasicAuth(url.QueryEscape(p.Config.ClientID), url.QueryEscape(p.Config.ClientSecret))
	}
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	req.Header.Set("Accept", "application/json")
	resp, err := p.http.Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	body, _ := io.ReadAll(io.LimitReader(resp.Body, maxBody))
	var tr tokenResponse
	if err := json.Unmarshal(body, &tr); err != nil {
		return nil, fmt.Errorf("token decode (HTTP %d): %w body=%s", resp.StatusCode, err, truncate(string(body), 200))
	}
	if tr.Error != "" {
		return nil, fmt.Errorf("token endpoint: %s — %s", tr.Error, tr.ErrorDesc)
	}
	if resp.StatusCode >= 400 {
		return nil, fmt.Errorf("token endpoint HTTP %d", resp.StatusCode)
	}
	if tr.IDToken == "" {
		return nil, errors.New("token response has no id_token (is the `openid` scope configured?)")
	}
	claims, err := p.verifyIDToken(ctx, tr.IDToken, ar.Nonce)
	if err != nil {
		return nil, fmt.Errorf("id_token: %w", err)
	}
	ui := &Userinfo{
		Sub:               claims.Sub,
		Email:             claims.Email,
		EmailVerified:     claims.emailVerified(),
		PreferredUsername: claims.PreferredUsername,
		Name:              claims.Name,
	}

	if p.Discover.UserinfoURL == "" || tr.AccessToken == "" {
		return ui, nil
	}
	extra, err := p.fetchUserinfo(ctx, tr.AccessToken)
	if err != nil {
		return nil, err
	}
	// OIDC Core §5.3.2: the UserInfo sub MUST match the ID token's.
	if extra.Sub != ui.Sub {
		return nil, fmt.Errorf("userinfo sub %q does not match id_token sub %q", extra.Sub, ui.Sub)
	}
	if extra.Email != "" {
		ui.Email = extra.Email
		ui.EmailVerified = extra.emailVerified()
	}
	if extra.PreferredUsername != "" {
		ui.PreferredUsername = extra.PreferredUsername
	}
	if extra.Name != "" {
		ui.Name = extra.Name
	}
	return ui, nil
}

func (p *Provider) fetchUserinfo(ctx context.Context, accessToken string) (*claimSet, error) {
	uReq, err := http.NewRequestWithContext(ctx, "GET", p.Discover.UserinfoURL, nil)
	if err != nil {
		return nil, err
	}
	uReq.Header.Set("Authorization", "Bearer "+accessToken)
	uReq.Header.Set("Accept", "application/json")
	uResp, err := p.http.Do(uReq)
	if err != nil {
		return nil, err
	}
	defer uResp.Body.Close()
	uBody, _ := io.ReadAll(io.LimitReader(uResp.Body, maxBody))
	if uResp.StatusCode >= 400 {
		return nil, fmt.Errorf("userinfo HTTP %d: %s", uResp.StatusCode, truncate(string(uBody), 200))
	}
	var c claimSet
	if err := json.Unmarshal(uBody, &c); err != nil {
		return nil, fmt.Errorf("userinfo decode: %w body=%s", err, truncate(string(uBody), 200))
	}
	if c.Sub == "" {
		return nil, errors.New("userinfo missing sub claim")
	}
	return &c, nil
}

// =============================================================================
// ID token verification
// =============================================================================

type jwtHeader struct {
	Alg string `json:"alg"`
	Kid string `json:"kid"`
}

// verifyIDToken checks the JWS signature against the issuer's JWKS and
// validates iss, aud/azp, exp, nbf, iat and nonce. Returns the claims.
func (p *Provider) verifyIDToken(ctx context.Context, raw, nonce string) (*claimSet, error) {
	parts := strings.Split(raw, ".")
	if len(parts) != 3 {
		return nil, errors.New("malformed JWT")
	}
	hb, err := base64.RawURLEncoding.DecodeString(parts[0])
	if err != nil {
		return nil, fmt.Errorf("header: %w", err)
	}
	var hdr jwtHeader
	if err := json.Unmarshal(hb, &hdr); err != nil {
		return nil, fmt.Errorf("header: %w", err)
	}
	sig, err := base64.RawURLEncoding.DecodeString(parts[2])
	if err != nil {
		return nil, fmt.Errorf("signature: %w", err)
	}
	key, err := p.keyFor(ctx, hdr.Kid)
	if err != nil {
		return nil, err
	}
	if err := verifySignature(hdr.Alg, key, []byte(parts[0]+"."+parts[1]), sig); err != nil {
		return nil, err
	}

	pb, err := base64.RawURLEncoding.DecodeString(parts[1])
	if err != nil {
		return nil, fmt.Errorf("payload: %w", err)
	}
	var c claimSet
	dec := json.NewDecoder(strings.NewReader(string(pb)))
	dec.UseNumber()
	if err := dec.Decode(&c); err != nil {
		return nil, fmt.Errorf("payload: %w", err)
	}

	if c.Iss != p.Discover.Issuer {
		return nil, fmt.Errorf("iss %q is not %q", c.Iss, p.Discover.Issuer)
	}
	if c.Sub == "" {
		return nil, errors.New("missing sub")
	}
	audOK := false
	for _, a := range c.Aud {
		if a == p.Config.ClientID {
			audOK = true
		}
	}
	if !audOK {
		return nil, fmt.Errorf("aud %v does not include client_id %q", []string(c.Aud), p.Config.ClientID)
	}
	if (len(c.Aud) > 1 || c.Azp != "") && c.Azp != p.Config.ClientID {
		return nil, fmt.Errorf("azp %q is not client_id %q", c.Azp, p.Config.ClientID)
	}
	now := p.now()
	exp, ok := numericDate(c.Exp)
	if !ok {
		return nil, errors.New("missing exp")
	}
	if now.After(exp.Add(clockSkew)) {
		return nil, fmt.Errorf("expired at %s", exp.UTC().Format(time.RFC3339))
	}
	if nbf, ok := numericDate(c.Nbf); ok && now.Add(clockSkew).Before(nbf) {
		return nil, errors.New("not valid yet (nbf)")
	}
	if iat, ok := numericDate(c.Iat); ok && now.Add(clockSkew).Before(iat) {
		return nil, errors.New("issued in the future (iat)")
	}
	if nonce == "" || subtle.ConstantTimeCompare([]byte(c.Nonce), []byte(nonce)) != 1 {
		return nil, errors.New("nonce mismatch")
	}
	return &c, nil
}

func numericDate(n *json.Number) (time.Time, bool) {
	if n == nil {
		return time.Time{}, false
	}
	f, err := n.Float64()
	if err != nil {
		return time.Time{}, false
	}
	return time.Unix(int64(f), 0), true
}

func verifySignature(alg string, key crypto.PublicKey, signed, sig []byte) error {
	var h crypto.Hash
	switch alg {
	case "RS256", "PS256", "ES256":
		h = crypto.SHA256
	case "RS384", "PS384", "ES384":
		h = crypto.SHA384
	case "RS512", "PS512", "ES512":
		h = crypto.SHA512
	default:
		// Rejects "none" and HMAC algs (which would let anyone holding the
		// client secret — or the public key, in the classic confusion
		// attack — forge tokens).
		return fmt.Errorf("unsupported alg %q", alg)
	}
	hasher := h.New()
	hasher.Write(signed)
	digest := hasher.Sum(nil)

	switch k := key.(type) {
	case *rsa.PublicKey:
		var err error
		switch alg[:2] {
		case "RS":
			err = rsa.VerifyPKCS1v15(k, h, digest, sig)
		case "PS":
			err = rsa.VerifyPSS(k, h, digest, sig, &rsa.PSSOptions{SaltLength: rsa.PSSSaltLengthEqualsHash})
		default:
			return fmt.Errorf("alg %s does not match RSA key", alg)
		}
		if err != nil {
			return errors.New("invalid signature")
		}
		return nil
	case *ecdsa.PublicKey:
		if alg[:2] != "ES" {
			return fmt.Errorf("alg %s does not match EC key", alg)
		}
		size := (k.Curve.Params().BitSize + 7) / 8
		if len(sig) != 2*size {
			return errors.New("invalid signature")
		}
		r := new(big.Int).SetBytes(sig[:size])
		s := new(big.Int).SetBytes(sig[size:])
		if !ecdsa.Verify(k, digest, r, s) {
			return errors.New("invalid signature")
		}
		return nil
	}
	return fmt.Errorf("unsupported key type %T", key)
}

// keyFor returns the signing key for kid, refreshing the JWKS once when the
// kid is unknown (IdP key rotation).
func (p *Provider) keyFor(ctx context.Context, kid string) (crypto.PublicKey, error) {
	p.keysMu.Lock()
	defer p.keysMu.Unlock()
	if k, ok := p.keys[kid]; ok {
		return k, nil
	}
	keys, err := p.fetchJWKS(ctx)
	if err != nil {
		return nil, err
	}
	p.keys = keys
	if k, ok := keys[kid]; ok {
		return k, nil
	}
	if kid == "" && len(keys) == 1 {
		// Token without kid, single-key JWKS: unambiguous.
		for _, k := range keys {
			return k, nil
		}
	}
	return nil, fmt.Errorf("no JWKS key for kid %q", kid)
}

type jwk struct {
	Kty string `json:"kty"`
	Kid string `json:"kid"`
	Use string `json:"use"`
	N   string `json:"n"`
	E   string `json:"e"`
	Crv string `json:"crv"`
	X   string `json:"x"`
	Y   string `json:"y"`
}

func (p *Provider) fetchJWKS(ctx context.Context) (map[string]crypto.PublicKey, error) {
	req, err := http.NewRequestWithContext(ctx, "GET", p.Discover.JwksURL, nil)
	if err != nil {
		return nil, err
	}
	resp, err := p.http.Do(req)
	if err != nil {
		return nil, fmt.Errorf("jwks: %w", err)
	}
	defer resp.Body.Close()
	if resp.StatusCode >= 400 {
		return nil, fmt.Errorf("jwks HTTP %d", resp.StatusCode)
	}
	var set struct {
		Keys []jwk `json:"keys"`
	}
	if err := json.NewDecoder(io.LimitReader(resp.Body, maxBody)).Decode(&set); err != nil {
		return nil, fmt.Errorf("jwks decode: %w", err)
	}
	out := map[string]crypto.PublicKey{}
	unnamed := 0
	for _, k := range set.Keys {
		if k.Use == "enc" {
			continue
		}
		pub, err := k.publicKey()
		if err != nil {
			continue // skip key types we can't use rather than failing the set
		}
		out[k.Kid] = pub
		if k.Kid == "" {
			unnamed++
		}
	}
	if unnamed > 1 {
		// Several kid-less keys are ambiguous; refuse rather than guess.
		delete(out, "")
	}
	if len(out) == 0 {
		return nil, errors.New("jwks has no usable signing keys")
	}
	return out, nil
}

func (k jwk) publicKey() (crypto.PublicKey, error) {
	switch k.Kty {
	case "RSA":
		n, err := base64.RawURLEncoding.DecodeString(k.N)
		if err != nil {
			return nil, err
		}
		e, err := base64.RawURLEncoding.DecodeString(k.E)
		if err != nil {
			return nil, err
		}
		eInt := new(big.Int).SetBytes(e)
		if len(n) == 0 || !eInt.IsInt64() || eInt.Int64() < 3 {
			return nil, errors.New("bad RSA key")
		}
		return &rsa.PublicKey{N: new(big.Int).SetBytes(n), E: int(eInt.Int64())}, nil
	case "EC":
		var curve elliptic.Curve
		switch k.Crv {
		case "P-256":
			curve = elliptic.P256()
		case "P-384":
			curve = elliptic.P384()
		case "P-521":
			curve = elliptic.P521()
		default:
			return nil, fmt.Errorf("unsupported curve %q", k.Crv)
		}
		x, err := base64.RawURLEncoding.DecodeString(k.X)
		if err != nil {
			return nil, err
		}
		y, err := base64.RawURLEncoding.DecodeString(k.Y)
		if err != nil {
			return nil, err
		}
		pub := &ecdsa.PublicKey{Curve: curve, X: new(big.Int).SetBytes(x), Y: new(big.Int).SetBytes(y)}
		if !curve.IsOnCurve(pub.X, pub.Y) {
			return nil, errors.New("EC point not on curve")
		}
		return pub, nil
	}
	return nil, fmt.Errorf("unsupported kty %q", k.Kty)
}

// =============================================================================
// Registry
// =============================================================================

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
	sort.Slice(out, func(i, j int) bool { return out[i].Name < out[j].Name })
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
