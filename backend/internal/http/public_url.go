package http

import (
	"net/http"
	"net/url"
	"strings"
)

// normalizePublicURL trims a trailing slash and rejects junk so callers can
// safely string-concatenate. Returns "" if input is "" or unparseable.
func normalizePublicURL(s string) string {
	s = strings.TrimSpace(s)
	if s == "" {
		return ""
	}
	u, err := url.Parse(s)
	if err != nil || u.Scheme == "" || u.Host == "" {
		return ""
	}
	u.Path = strings.TrimRight(u.Path, "/")
	u.RawQuery = ""
	u.Fragment = ""
	return u.String()
}

// publicBaseURL returns the externally-visible base URL of this forged
// instance, with no trailing slash. Resolution order:
//
//  1. FORGED_PUBLIC_URL (set in config) — wins unconditionally.
//  2. X-Forwarded-Proto + X-Forwarded-Host — honored when forged is behind
//     a reverse proxy (Caddy/nginx/Traefik), so links use the user-facing host.
//  3. r.TLS + r.Host — direct request, no proxy.
//
// This is the function to call when generating any URL that will be shown
// to a user (clone URLs, email links, OAuth redirects).
func (h *Handler) publicBaseURL(r *http.Request) string {
	if h.publicBase != "" {
		return h.publicBase
	}
	scheme := "http"
	if r.TLS != nil {
		scheme = "https"
	}
	if v := strings.TrimSpace(r.Header.Get("X-Forwarded-Proto")); v != "" {
		// May be "https, http" if there are multiple proxies — take the first.
		if i := strings.Index(v, ","); i >= 0 {
			v = strings.TrimSpace(v[:i])
		}
		if v == "http" || v == "https" {
			scheme = v
		}
	}
	host := r.Host
	if v := strings.TrimSpace(r.Header.Get("X-Forwarded-Host")); v != "" {
		if i := strings.Index(v, ","); i >= 0 {
			v = strings.TrimSpace(v[:i])
		}
		host = v
	}
	return scheme + "://" + host
}

// publicSSHHost returns the host[:port] users should use for ssh:// clones.
// Resolution order:
//
//  1. FORGED_SSH_PUBLIC_HOST — explicit override.
//  2. host portion of FORGED_PUBLIC_URL + sshAddr port (e.g. forge.example.com:2222).
//  3. host portion of the request + sshAddr port — for direct/dev access.
func (h *Handler) publicSSHHost(r *http.Request) string {
	if h.sshPublicHost != "" {
		return h.sshPublicHost
	}
	port := ""
	if h.sshAddr != "" {
		if i := strings.LastIndex(h.sshAddr, ":"); i >= 0 {
			port = h.sshAddr[i:]
		}
	}
	if h.publicBase != "" {
		if u, err := url.Parse(h.publicBase); err == nil && u.Host != "" {
			host := u.Hostname()
			return host + port
		}
	}
	host := r.Host
	if v := strings.TrimSpace(r.Header.Get("X-Forwarded-Host")); v != "" {
		if i := strings.Index(v, ","); i >= 0 {
			v = strings.TrimSpace(v[:i])
		}
		host = v
	}
	if i := strings.LastIndex(host, ":"); i >= 0 {
		host = host[:i]
	}
	return host + port
}

// repoCloneURLs returns (httpURL, sshURL) for a given repo, ready to display.
func (h *Handler) repoCloneURLs(r *http.Request, owner, name string) (string, string) {
	httpURL := h.publicBaseURL(r) + "/" + owner + "/" + name + ".git"
	sshURL := "ssh://git@" + h.publicSSHHost(r) + "/" + owner + "/" + name + ".git"
	return httpURL, sshURL
}
