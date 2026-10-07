package http

import (
	"crypto/tls"
	"net/http/httptest"
	"testing"
)

func TestPublicBaseURL_ResolutionOrder(t *testing.T) {
	t.Parallel()
	type tc struct {
		name    string
		base    string // h.publicBase
		scheme  string // X-Forwarded-Proto
		fwdHost string // X-Forwarded-Host
		host    string // r.Host
		tls     bool
		want    string
	}
	cases := []tc{
		{"explicit base wins over everything", "https://forge.example.com", "http", "other.host", "127.0.0.1:18400", false, "https://forge.example.com"},
		{"x-forwarded honored when no base", "", "https", "forge.example.com", "127.0.0.1:18400", false, "https://forge.example.com"},
		{"x-forwarded honored even when r.TLS", "", "http", "forge.example.com", "127.0.0.1:18400", true, "http://forge.example.com"},
		{"r.TLS recognized when no headers", "", "", "", "127.0.0.1:18400", true, "https://127.0.0.1:18400"},
		{"plain falls back to r.Host http", "", "", "", "127.0.0.1:18400", false, "http://127.0.0.1:18400"},
		{"x-forwarded multiple proxies takes first", "", "https,http", "forge.example.com,internal", "127.0.0.1:18400", false, "https://forge.example.com"},
		{"junk x-forwarded-proto ignored", "", "gopher", "forge.example.com", "127.0.0.1:18400", false, "http://forge.example.com"},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			h := &Handler{publicBase: c.base}
			r := httptest.NewRequest("GET", "/", nil)
			r.Host = c.host
			if c.scheme != "" {
				r.Header.Set("X-Forwarded-Proto", c.scheme)
			}
			if c.fwdHost != "" {
				r.Header.Set("X-Forwarded-Host", c.fwdHost)
			}
			if c.tls {
				r.TLS = &tls.ConnectionState{}
			}
			got := h.publicBaseURL(r)
			if got != c.want {
				t.Errorf("publicBaseURL: got %q, want %q", got, c.want)
			}
		})
	}
}

func TestPublicSSHHost_DerivedFromBase(t *testing.T) {
	t.Parallel()
	h := &Handler{publicBase: "https://forge.example.com", sshAddr: ":2222"}
	r := httptest.NewRequest("GET", "/", nil)
	r.Host = "127.0.0.1:18400"
	got := h.publicSSHHost(r)
	want := "forge.example.com:2222"
	if got != want {
		t.Errorf("publicSSHHost (derived): got %q, want %q", got, want)
	}
}

func TestPublicSSHHost_Override(t *testing.T) {
	t.Parallel()
	h := &Handler{sshPublicHost: "git.example.com:2222"}
	r := httptest.NewRequest("GET", "/", nil)
	r.Host = "127.0.0.1:18400"
	got := h.publicSSHHost(r)
	if got != "git.example.com:2222" {
		t.Errorf("publicSSHHost (override): got %q, want git.example.com:2222", got)
	}
}

func TestPublicSSHHost_FallbackFromForwardedHeader(t *testing.T) {
	t.Parallel()
	h := &Handler{sshAddr: ":2222"}
	r := httptest.NewRequest("GET", "/", nil)
	r.Host = "127.0.0.1:18400"
	r.Header.Set("X-Forwarded-Host", "forge.example.com:443")
	got := h.publicSSHHost(r)
	want := "forge.example.com:2222"
	if got != want {
		t.Errorf("publicSSHHost (forwarded): got %q, want %q", got, want)
	}
}

func TestNormalizePublicURL(t *testing.T) {
	t.Parallel()
	cases := map[string]string{
		"":                               "",
		"   ":                            "",
		"not a url":                      "",
		"forge.example.com":              "", // missing scheme
		"https://forge.example.com":      "https://forge.example.com",
		"https://forge.example.com/":     "https://forge.example.com",
		"https://forge.example.com/foo/": "https://forge.example.com/foo",
		"https://forge.example.com?x=1":  "https://forge.example.com",
	}
	for in, want := range cases {
		if got := normalizePublicURL(in); got != want {
			t.Errorf("normalizePublicURL(%q) = %q, want %q", in, got, want)
		}
	}
}
