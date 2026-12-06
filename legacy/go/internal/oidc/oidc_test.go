package oidc

import (
	"context"
	"crypto"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/hmac"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"math/big"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"sync"
	"testing"
	"time"
)

// fakeOP is an in-process OpenID Provider: discovery, /authorize (records
// nonce + PKCE challenge, redirects with a code), /token (checks client
// credentials, redirect_uri and the PKCE verifier, returns a signed ID
// token), /jwks and /userinfo. Hooks let each test corrupt one thing.
type fakeOP struct {
	t   *testing.T
	srv *httptest.Server

	mu           sync.Mutex
	rsaKey       *rsa.PrivateKey
	kid          string
	ecKey        *ecdsa.PrivateKey // published in JWKS as kid "ec-1"
	grants       map[string]opGrant
	disc         map[string]any                   // discovery overrides (nil value = delete)
	claims       func(map[string]any)             // mutate ID token claims
	header       func(map[string]any)             // mutate JOSE header
	sign         func(signingInput string) []byte // replace the signature
	userinfo     map[string]any                   // nil → derived from ID token claims
	noIDToken    bool
	noUserinfo   bool
	requireBasic bool
	jwksHits     int
}

type opGrant struct {
	nonce, challenge, redirectURI string
}

const (
	testClientID     = "forged-client"
	testClientSecret = "s3cret"
	testRedirect     = "https://forged.example/api/auth/oidc/kc/callback"
)

func newFakeOP(t *testing.T) *fakeOP {
	t.Helper()
	rk, err := rsa.GenerateKey(rand.Reader, 2048)
	if err != nil {
		t.Fatal(err)
	}
	ek, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	op := &fakeOP{t: t, rsaKey: rk, kid: "rsa-1", ecKey: ek, grants: map[string]opGrant{}}
	mux := http.NewServeMux()
	mux.HandleFunc("/.well-known/openid-configuration", op.discovery)
	mux.HandleFunc("/authorize", op.authorize)
	mux.HandleFunc("/token", op.token)
	mux.HandleFunc("/jwks", op.jwks)
	mux.HandleFunc("/userinfo", op.userinfoHandler)
	op.srv = httptest.NewServer(mux)
	t.Cleanup(op.srv.Close)
	return op
}

func (op *fakeOP) issuer() string { return op.srv.URL }

func (op *fakeOP) discovery(w http.ResponseWriter, r *http.Request) {
	op.mu.Lock()
	defer op.mu.Unlock()
	doc := map[string]any{
		"issuer":                                op.srv.URL,
		"authorization_endpoint":                op.srv.URL + "/authorize",
		"token_endpoint":                        op.srv.URL + "/token",
		"userinfo_endpoint":                     op.srv.URL + "/userinfo",
		"jwks_uri":                              op.srv.URL + "/jwks",
		"token_endpoint_auth_methods_supported": []string{"client_secret_post"},
	}
	if op.noUserinfo {
		delete(doc, "userinfo_endpoint")
	}
	for k, v := range op.disc {
		if v == nil {
			delete(doc, k)
		} else {
			doc[k] = v
		}
	}
	_ = json.NewEncoder(w).Encode(doc)
}

func (op *fakeOP) authorize(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	if q.Get("response_type") != "code" || q.Get("client_id") != testClientID ||
		q.Get("code_challenge_method") != "S256" || q.Get("nonce") == "" {
		http.Error(w, "bad authorize request", http.StatusBadRequest)
		return
	}
	code := "code-" + NewState()
	op.mu.Lock()
	op.grants[code] = opGrant{nonce: q.Get("nonce"), challenge: q.Get("code_challenge"), redirectURI: q.Get("redirect_uri")}
	op.mu.Unlock()
	http.Redirect(w, r, q.Get("redirect_uri")+"?code="+code+"&state="+url.QueryEscape(q.Get("state")), http.StatusFound)
}

func tokenError(w http.ResponseWriter, code, desc string) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(http.StatusBadRequest)
	_ = json.NewEncoder(w).Encode(map[string]string{"error": code, "error_description": desc})
}

func (op *fakeOP) token(w http.ResponseWriter, r *http.Request) {
	if err := r.ParseForm(); err != nil {
		tokenError(w, "invalid_request", err.Error())
		return
	}
	op.mu.Lock()
	g, ok := op.grants[r.PostForm.Get("code")]
	delete(op.grants, r.PostForm.Get("code"))
	requireBasic := op.requireBasic
	op.mu.Unlock()
	client, secret, basic := r.BasicAuth()
	valid := !basic && r.PostForm.Get("client_id") == testClientID && r.PostForm.Get("client_secret") == testClientSecret
	if requireBasic {
		valid = basic && client == testClientID && secret == testClientSecret &&
			!r.PostForm.Has("client_id") && !r.PostForm.Has("client_secret")
	}
	switch {
	case !valid:
		tokenError(w, "invalid_client", "bad client credentials")
		return
	case !ok:
		tokenError(w, "invalid_grant", "unknown code")
		return
	case r.PostForm.Get("redirect_uri") != g.redirectURI:
		tokenError(w, "invalid_grant", "redirect_uri mismatch")
		return
	case pkceChallenge(r.PostForm.Get("code_verifier")) != g.challenge:
		tokenError(w, "invalid_grant", "PKCE verification failed")
		return
	}
	resp := map[string]any{"access_token": "at-" + g.nonce, "token_type": "Bearer", "expires_in": 300}
	op.mu.Lock()
	noID := op.noIDToken
	op.mu.Unlock()
	if !noID {
		resp["id_token"] = op.idToken(g.nonce)
	}
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(resp)
}

func (op *fakeOP) baseClaims(nonce string) map[string]any {
	now := time.Now()
	return map[string]any{
		"iss":                op.srv.URL,
		"sub":                "kc-user-42",
		"aud":                testClientID,
		"exp":                now.Add(5 * time.Minute).Unix(),
		"iat":                now.Unix(),
		"nonce":              nonce,
		"email":              "carol@corp.example",
		"email_verified":     true,
		"preferred_username": "carol",
		"name":               "Carol C",
	}
}

func (op *fakeOP) idToken(nonce string) string {
	op.mu.Lock()
	defer op.mu.Unlock()
	claims := op.baseClaims(nonce)
	if op.claims != nil {
		op.claims(claims)
	}
	hdr := map[string]any{"alg": "RS256", "kid": op.kid, "typ": "JWT"}
	if op.header != nil {
		op.header(hdr)
	}
	return signJWT(hdr, claims, func(in string) []byte {
		if op.sign != nil {
			return op.sign(in)
		}
		return rsaSign(op.rsaKey, crypto.SHA256, in)
	})
}

func signJWT(hdr, claims map[string]any, sign func(string) []byte) string {
	hb, _ := json.Marshal(hdr)
	cb, _ := json.Marshal(claims)
	in := base64.RawURLEncoding.EncodeToString(hb) + "." + base64.RawURLEncoding.EncodeToString(cb)
	return in + "." + base64.RawURLEncoding.EncodeToString(sign(in))
}

func rsaSign(k *rsa.PrivateKey, h crypto.Hash, in string) []byte {
	hh := h.New()
	hh.Write([]byte(in))
	sig, err := rsa.SignPKCS1v15(rand.Reader, k, h, hh.Sum(nil))
	if err != nil {
		panic(err)
	}
	return sig
}

func ecSign(k *ecdsa.PrivateKey, in string) []byte {
	sum := sha256.Sum256([]byte(in))
	r, s, err := ecdsa.Sign(rand.Reader, k, sum[:])
	if err != nil {
		panic(err)
	}
	out := make([]byte, 64)
	r.FillBytes(out[:32])
	s.FillBytes(out[32:])
	return out
}

func b64(b []byte) string { return base64.RawURLEncoding.EncodeToString(b) }

func (op *fakeOP) jwks(w http.ResponseWriter, r *http.Request) {
	op.mu.Lock()
	defer op.mu.Unlock()
	op.jwksHits++
	keys := []map[string]string{
		{"kty": "RSA", "kid": op.kid, "use": "sig", "n": b64(op.rsaKey.N.Bytes()), "e": b64(big.NewInt(int64(op.rsaKey.E)).Bytes())},
		{"kty": "EC", "kid": "ec-1", "crv": "P-256", "x": b64(op.ecKey.X.Bytes()), "y": b64(op.ecKey.Y.Bytes())},
		{"kty": "RSA", "kid": "enc-1", "use": "enc", "n": b64(op.rsaKey.N.Bytes()), "e": "AQAB"},
		{"kty": "oct", "kid": "sym", "k": "c2VjcmV0"},
	}
	_ = json.NewEncoder(w).Encode(map[string]any{"keys": keys})
}

func (op *fakeOP) userinfoHandler(w http.ResponseWriter, r *http.Request) {
	if !strings.HasPrefix(r.Header.Get("Authorization"), "Bearer at-") {
		w.WriteHeader(http.StatusUnauthorized)
		return
	}
	op.mu.Lock()
	ui := op.userinfo
	op.mu.Unlock()
	if ui == nil {
		ui = map[string]any{"sub": "kc-user-42", "email": "carol@corp.example", "email_verified": "true", "name": "Carol from UserInfo"}
	}
	_ = json.NewEncoder(w).Encode(ui)
}

func (op *fakeOP) set(fn func(op *fakeOP)) {
	op.mu.Lock()
	defer op.mu.Unlock()
	fn(op)
}

func (op *fakeOP) provider() *Provider {
	op.t.Helper()
	p, err := New(ProviderConfig{
		Name: "kc", DisplayName: "Keycloak", Issuer: op.issuer() + "/",
		ClientID: testClientID, ClientSecret: testClientSecret,
	})
	if err != nil {
		op.t.Fatalf("New: %v", err)
	}
	return p
}

// login runs AuthURL → /authorize → Exchange with the given AuthRequest.
func (op *fakeOP) login(p *Provider, ar AuthRequest) (*Userinfo, error) {
	op.t.Helper()
	client := &http.Client{CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	resp, err := client.Get(p.AuthURL(testRedirect, ar))
	if err != nil {
		op.t.Fatalf("authorize: %v", err)
	}
	resp.Body.Close()
	if resp.StatusCode != http.StatusFound {
		op.t.Fatalf("authorize status %d", resp.StatusCode)
	}
	cb, _ := url.Parse(resp.Header.Get("Location"))
	if got := cb.Query().Get("state"); got != ar.State {
		op.t.Fatalf("state not echoed: %q", got)
	}
	return p.Exchange(context.Background(), cb.Query().Get("code"), testRedirect, ar)
}

// ---------------- discovery ----------------

func TestNew_DiscoveryAndDefaults(t *testing.T) {
	op := newFakeOP(t)
	p := op.provider()
	if p.Discover.TokenURL != op.issuer()+"/token" || p.Discover.JwksURL != op.issuer()+"/jwks" {
		t.Errorf("discovered = %+v", p.Discover)
	}
	if strings.Join(p.Config.Scopes, " ") != "openid profile email" {
		t.Errorf("default scopes = %v", p.Config.Scopes)
	}
}

func TestNew_DiscoveryErrors(t *testing.T) {
	if _, err := New(ProviderConfig{Issuer: "https://x"}); err == nil {
		t.Error("missing client id accepted")
	}
	cases := map[string]map[string]any{
		"issuer mismatch":   {"issuer": "https://evil.example"},
		"missing jwks_uri":  {"jwks_uri": nil},
		"missing token url": {"token_endpoint": nil},
	}
	for name, override := range cases {
		t.Run(name, func(t *testing.T) {
			op := newFakeOP(t)
			op.set(func(op *fakeOP) { op.disc = override })
			if _, err := New(ProviderConfig{Issuer: op.issuer(), ClientID: testClientID}); err == nil {
				t.Error("New accepted a bad discovery document")
			}
		})
	}
	t.Run("http error", func(t *testing.T) {
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			http.Error(w, "boom", http.StatusInternalServerError)
		}))
		defer srv.Close()
		if _, err := New(ProviderConfig{Issuer: srv.URL, ClientID: "c"}); err == nil || !strings.Contains(err.Error(), "500") {
			t.Errorf("err = %v", err)
		}
	})
	t.Run("unreachable", func(t *testing.T) {
		if _, err := New(ProviderConfig{Issuer: "http://127.0.0.1:1", ClientID: "c"}); err == nil {
			t.Error("unreachable issuer accepted")
		}
	})
}

// ---------------- auth request ----------------

func TestAuthURLCarriesStateNonceAndPKCE(t *testing.T) {
	op := newFakeOP(t)
	p := op.provider()
	ar := NewAuthRequest()
	u, err := url.Parse(p.AuthURL(testRedirect, ar))
	if err != nil {
		t.Fatal(err)
	}
	q := u.Query()
	want := map[string]string{
		"response_type":         "code",
		"client_id":             testClientID,
		"redirect_uri":          testRedirect,
		"scope":                 "openid profile email",
		"state":                 ar.State,
		"nonce":                 ar.Nonce,
		"code_challenge_method": "S256",
	}
	for k, v := range want {
		if q.Get(k) != v {
			t.Errorf("%s = %q, want %q", k, q.Get(k), v)
		}
	}
	sum := sha256.Sum256([]byte(ar.CodeVerifier))
	if q.Get("code_challenge") != b64(sum[:]) {
		t.Error("code_challenge is not S256(verifier)")
	}
	if strings.Contains(u.RawQuery, ar.CodeVerifier) {
		t.Error("PKCE verifier leaked into the authorize URL")
	}

	p.Discover.AuthURL = "https://idp.example/auth?tenant=x"
	if got := p.AuthURL(testRedirect, ar); !strings.HasPrefix(got, "https://idp.example/auth?tenant=x&") {
		t.Errorf("existing query not preserved: %s", got)
	}
}

func TestAuthRequestEncoding(t *testing.T) {
	a, b := NewAuthRequest(), NewAuthRequest()
	if a.State == b.State || a.Nonce == b.Nonce || a.CodeVerifier == b.CodeVerifier || a.State == a.Nonce {
		t.Fatal("AuthRequest values are not random")
	}
	if len(a.CodeVerifier) < 43 {
		t.Errorf("PKCE verifier too short for RFC 7636: %d", len(a.CodeVerifier))
	}
	got, ok := DecodeAuthRequest(a.Encode())
	if !ok || got != a {
		t.Errorf("round trip: %+v %v", got, ok)
	}
	for _, bad := range []string{"", "a.b", "a..c", "a.b.c.d"} {
		if _, ok := DecodeAuthRequest(bad); ok {
			t.Errorf("DecodeAuthRequest(%q) accepted", bad)
		}
	}
	if !a.StateMatches(a.State) || a.StateMatches(b.State) || a.StateMatches("") {
		t.Error("StateMatches wrong")
	}
}

// ---------------- exchange ----------------

func TestExchange_Success(t *testing.T) {
	op := newFakeOP(t)
	p := op.provider()
	ui, err := op.login(p, NewAuthRequest())
	if err != nil {
		t.Fatalf("Exchange: %v", err)
	}
	if ui.Sub != "kc-user-42" || ui.Email != "carol@corp.example" || !ui.EmailVerified ||
		ui.PreferredUsername != "carol" || ui.Name != "Carol from UserInfo" {
		t.Errorf("userinfo = %+v", ui)
	}
	// JWKS is cached across logins.
	if _, err := op.login(p, NewAuthRequest()); err != nil {
		t.Fatal(err)
	}
	op.mu.Lock()
	hits := op.jwksHits
	op.mu.Unlock()
	if hits != 1 {
		t.Errorf("JWKS fetched %d times, want 1 (cached)", hits)
	}
}

func TestExchange_TokenEndpointAuthentication(t *testing.T) {
	for _, tc := range []struct {
		name    string
		methods []string
	}{
		{name: "discovery default"},
		{name: "basic only", methods: []string{"client_secret_basic"}},
		{name: "prefer basic", methods: []string{"client_secret_post", "client_secret_basic"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			op := newFakeOP(t)
			op.set(func(op *fakeOP) {
				op.requireBasic = true
				op.disc = make(map[string]any)
				if tc.methods == nil {
					op.disc["token_endpoint_auth_methods_supported"] = nil
				} else {
					op.disc["token_endpoint_auth_methods_supported"] = tc.methods
				}
			})
			if _, err := op.login(op.provider(), NewAuthRequest()); err != nil {
				t.Fatalf("Exchange: %v", err)
			}
		})
	}
}

func TestExchange_NoUserinfoEndpointUsesIDTokenClaims(t *testing.T) {
	op := newFakeOP(t)
	op.set(func(op *fakeOP) { op.noUserinfo = true })
	ui, err := op.login(op.provider(), NewAuthRequest())
	if err != nil {
		t.Fatal(err)
	}
	if ui.Name != "Carol C" || ui.Email != "carol@corp.example" || !ui.EmailVerified {
		t.Errorf("claims = %+v", ui)
	}
}

func TestExchange_ES256AndKeyRotation(t *testing.T) {
	op := newFakeOP(t)
	p := op.provider()
	op.set(func(op *fakeOP) {
		op.header = func(h map[string]any) { h["alg"], h["kid"] = "ES256", "ec-1" }
		op.sign = func(in string) []byte { return ecSign(op.ecKey, in) }
	})
	if _, err := op.login(p, NewAuthRequest()); err != nil {
		t.Fatalf("ES256: %v", err)
	}

	// IdP rotates its RSA key under a new kid: forged must refetch JWKS.
	newKey, _ := rsa.GenerateKey(rand.Reader, 2048)
	op.set(func(op *fakeOP) {
		op.header, op.sign = nil, nil
		op.rsaKey, op.kid = newKey, "rsa-2"
	})
	if _, err := op.login(p, NewAuthRequest()); err != nil {
		t.Fatalf("after rotation: %v", err)
	}
}

func TestExchange_RS384AndPS256(t *testing.T) {
	op := newFakeOP(t)
	p := op.provider()
	op.set(func(op *fakeOP) {
		op.header = func(h map[string]any) { h["alg"] = "RS384" }
		op.sign = func(in string) []byte { return rsaSign(op.rsaKey, crypto.SHA384, in) }
	})
	if _, err := op.login(p, NewAuthRequest()); err != nil {
		t.Fatalf("RS384: %v", err)
	}
	op.set(func(op *fakeOP) {
		op.header = func(h map[string]any) { h["alg"] = "PS256" }
		op.sign = func(in string) []byte {
			sum := sha256.Sum256([]byte(in))
			sig, _ := rsa.SignPSS(rand.Reader, op.rsaKey, crypto.SHA256, sum[:], &rsa.PSSOptions{SaltLength: rsa.PSSSaltLengthEqualsHash})
			return sig
		}
	})
	if _, err := op.login(p, NewAuthRequest()); err != nil {
		t.Fatalf("PS256: %v", err)
	}
}

func TestExchange_Rejections(t *testing.T) {
	attacker, _ := rsa.GenerateKey(rand.Reader, 2048)
	cases := []struct {
		name  string
		setup func(op *fakeOP)
		ar    func(ar AuthRequest) AuthRequest
		want  string
	}{
		{name: "bad signature (foreign key, same kid)", want: "invalid signature",
			setup: func(op *fakeOP) { op.sign = func(in string) []byte { return rsaSign(attacker, crypto.SHA256, in) } }},
		{name: "tampered payload", want: "invalid signature",
			setup: func(op *fakeOP) {
				op.sign = func(in string) []byte {
					// Signature over different claims than the ones sent.
					return rsaSign(op.rsaKey, crypto.SHA256, in+"x")
				}
			}},
		{name: "alg none", want: "unsupported alg",
			setup: func(op *fakeOP) {
				op.header = func(h map[string]any) { h["alg"] = "none" }
				op.sign = func(string) []byte { return nil }
			}},
		{name: "HS256 with client secret", want: "unsupported alg",
			setup: func(op *fakeOP) {
				op.header = func(h map[string]any) { h["alg"] = "HS256" }
				op.sign = func(in string) []byte {
					m := hmac.New(sha256.New, []byte(testClientSecret))
					m.Write([]byte(in))
					return m.Sum(nil)
				}
			}},
		{name: "alg/key type confusion", want: "does not match",
			setup: func(op *fakeOP) { op.header = func(h map[string]any) { h["alg"] = "ES256" } }},
		{name: "unknown kid", want: "no JWKS key",
			setup: func(op *fakeOP) { op.header = func(h map[string]any) { h["kid"] = "nope" } }},
		{name: "wrong issuer", want: "iss",
			setup: func(op *fakeOP) { op.claims = func(c map[string]any) { c["iss"] = "https://evil.example" } }},
		{name: "wrong audience", want: "aud",
			setup: func(op *fakeOP) { op.claims = func(c map[string]any) { c["aud"] = "some-other-client" } }},
		{name: "multi-audience without azp", want: "azp",
			setup: func(op *fakeOP) { op.claims = func(c map[string]any) { c["aud"] = []string{testClientID, "other"} } }},
		{name: "expired", want: "expired",
			setup: func(op *fakeOP) {
				op.claims = func(c map[string]any) { c["exp"] = time.Now().Add(-10 * time.Minute).Unix() }
			}},
		{name: "missing exp", want: "missing exp",
			setup: func(op *fakeOP) { op.claims = func(c map[string]any) { delete(c, "exp") } }},
		{name: "not yet valid", want: "nbf",
			setup: func(op *fakeOP) { op.claims = func(c map[string]any) { c["nbf"] = time.Now().Add(time.Hour).Unix() } }},
		{name: "issued in the future", want: "iat",
			setup: func(op *fakeOP) { op.claims = func(c map[string]any) { c["iat"] = time.Now().Add(time.Hour).Unix() } }},
		{name: "missing sub", want: "missing sub",
			setup: func(op *fakeOP) { op.claims = func(c map[string]any) { c["sub"] = "" } }},
		{name: "nonce mismatch", want: "nonce",
			setup: func(op *fakeOP) { op.claims = func(c map[string]any) { c["nonce"] = "replayed-nonce" } }},
		{name: "no id_token", want: "no id_token",
			setup: func(op *fakeOP) { op.noIDToken = true }},
		{name: "userinfo sub mismatch", want: "userinfo sub",
			setup: func(op *fakeOP) { op.userinfo = map[string]any{"sub": "someone-else", "email": "x@y"} }},
		{name: "userinfo without sub", want: "missing sub",
			setup: func(op *fakeOP) { op.userinfo = map[string]any{"email": "x@y"} }},
		{name: "PKCE verifier mismatch", want: "PKCE",
			ar: func(ar AuthRequest) AuthRequest {
				ar.CodeVerifier = "wrong-verifier-wrong-verifier-wrong-verifier"
				return ar
			}},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			op := newFakeOP(t)
			p := op.provider()
			if c.setup != nil {
				op.set(c.setup)
			}
			ar := NewAuthRequest()
			if c.ar != nil {
				// The authorize step uses the original request; Exchange
				// then presents the modified one.
				client := &http.Client{CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
				resp, err := client.Get(p.AuthURL(testRedirect, ar))
				if err != nil {
					t.Fatal(err)
				}
				resp.Body.Close()
				cb, _ := url.Parse(resp.Header.Get("Location"))
				_, err = p.Exchange(context.Background(), cb.Query().Get("code"), testRedirect, c.ar(ar))
				if err == nil || !strings.Contains(err.Error(), c.want) {
					t.Errorf("err = %v, want %q", err, c.want)
				}
				return
			}
			ui, err := op.login(p, ar)
			if err == nil || !strings.Contains(err.Error(), c.want) {
				t.Errorf("err = %v (ui %+v), want %q", err, ui, c.want)
			}
		})
	}
}

func TestExchange_TokenEndpointFailures(t *testing.T) {
	op := newFakeOP(t)
	p := op.provider()
	if _, err := p.Exchange(context.Background(), "never-issued", testRedirect, NewAuthRequest()); err == nil ||
		!strings.Contains(err.Error(), "invalid_grant") {
		t.Errorf("unknown code: %v", err)
	}

	p.Config.ClientSecret = "wrong"
	if _, err := op.login(p, NewAuthRequest()); err == nil || !strings.Contains(err.Error(), "invalid_client") {
		t.Errorf("bad secret: %v", err)
	}

	for name, h := range map[string]http.HandlerFunc{
		"non-json": func(w http.ResponseWriter, r *http.Request) { _, _ = w.Write([]byte("<html>oops")) },
		"5xx without error field": func(w http.ResponseWriter, r *http.Request) {
			w.WriteHeader(http.StatusBadGateway)
			_, _ = w.Write([]byte(`{}`))
		},
	} {
		srv := httptest.NewServer(h)
		p.Discover.TokenURL = srv.URL
		if _, err := p.Exchange(context.Background(), "c", testRedirect, NewAuthRequest()); err == nil {
			t.Errorf("%s: no error", name)
		}
		srv.Close()
	}
}

func TestVerifyIDToken_Malformed(t *testing.T) {
	op := newFakeOP(t)
	p := op.provider()
	for _, raw := range []string{"", "a.b", "!!.e30.sig", b64([]byte(`{"alg":"RS256"}`)) + ".!!.sig", b64([]byte(`{"alg":"RS256","kid":"rsa-1"}`)) + ".e30.!!"} {
		if _, err := p.verifyIDToken(context.Background(), raw, "n"); err == nil {
			t.Errorf("verifyIDToken(%q) accepted", raw)
		}
	}
}

func TestJWKParsing(t *testing.T) {
	for name, k := range map[string]jwk{
		"bad curve":    {Kty: "EC", Crv: "P-192", X: "AA", Y: "AA"},
		"off curve":    {Kty: "EC", Crv: "P-256", X: b64([]byte{1}), Y: b64([]byte{2})},
		"bad exponent": {Kty: "RSA", N: b64([]byte{1, 2, 3}), E: b64([]byte{1})},
		"bad base64":   {Kty: "RSA", N: "!!", E: "AQAB"},
		"unknown kty":  {Kty: "OKP"},
	} {
		if _, err := k.publicKey(); err == nil {
			t.Errorf("%s: accepted", name)
		}
	}
	for _, crv := range []string{"P-384", "P-521"} {
		c := map[string]elliptic.Curve{"P-384": elliptic.P384(), "P-521": elliptic.P521()}[crv]
		key, _ := ecdsa.GenerateKey(c, rand.Reader)
		if _, err := (jwk{Kty: "EC", Crv: crv, X: b64(key.X.Bytes()), Y: b64(key.Y.Bytes())}).publicKey(); err != nil {
			t.Errorf("%s: %v", crv, err)
		}
	}
}

func TestEmailVerifiedForms(t *testing.T) {
	for raw, want := range map[string]bool{`true`: true, `"true"`: true, `"TRUE"`: true, `false`: false, `"false"`: false, ``: false} {
		if got := (claimSet{EmailVerified: json.RawMessage(raw)}).emailVerified(); got != want {
			t.Errorf("email_verified %s → %v, want %v", raw, got, want)
		}
	}
}

// ---------------- registry ----------------

func TestRegistry(t *testing.T) {
	r := NewRegistry()
	r.Register(&Provider{Config: ProviderConfig{Name: "zeta", DisplayName: "Zeta SSO"}})
	r.Register(&Provider{Config: ProviderConfig{Name: "alpha"}})
	if _, ok := r.Get("alpha"); !ok {
		t.Fatal("Get alpha")
	}
	list := r.List()
	if len(list) != 2 || list[0].Name != "alpha" || list[0].DisplayName != "alpha" || list[1].DisplayName != "Zeta SSO" {
		t.Errorf("List = %+v (want sorted, display name falls back to name)", list)
	}
}

func TestTruncate(t *testing.T) {
	if truncate("abc", 5) != "abc" || truncate("abcdef", 3) != "abc…" {
		t.Error("truncate")
	}
}
