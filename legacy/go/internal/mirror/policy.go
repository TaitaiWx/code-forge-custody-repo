// Package mirror synchronizes Git branches and tags to approved destinations.
package mirror

import (
	"errors"
	"fmt"
	"net"
	"net/url"
	"strings"
	"unicode"
)

var ErrDestinationNotAllowed = errors.New("the destination origin is not allowed by the Forge operator")
var ErrDestinationURL = errors.New("use an HTTP or HTTPS repository URL without embedded credentials, a query, or a fragment")

// Policy authorizes exact origins, including their scheme and effective port.
// It is read-only once constructed.
type Policy struct{ origins map[string]bool }

func NewPolicy(origins []string) (Policy, error) {
	p := Policy{origins: make(map[string]bool)}
	for i, raw := range origins {
		raw = strings.TrimSpace(raw)
		if raw == "" {
			continue
		}
		u, err := parseHTTPURL(raw)
		if err != nil || (u.Path != "" && u.Path != "/") {
			return Policy{}, fmt.Errorf("push mirror origin %d must contain only its HTTP or HTTPS scheme, host, and optional port", i+1)
		}
		p.origins[origin(u)] = true
	}
	return p, nil
}

func (p Policy) Available() bool { return len(p.origins) != 0 }

func (p Policy) Destination(raw string) (string, error) {
	u, err := parseHTTPURL(raw)
	if err != nil || !strings.HasPrefix(u.Path, "/") || strings.Trim(u.Path, "/") == "" {
		return "", ErrDestinationURL
	}
	if !p.origins[origin(u)] {
		return "", ErrDestinationNotAllowed
	}
	u.Host = strings.ToLower(u.Host)
	if u.Port() == defaultPort(u.Scheme) {
		u.Host = strings.TrimSuffix(u.Host, ":"+u.Port())
	}
	return u.String(), nil
}

func parseHTTPURL(raw string) (*url.URL, error) {
	if len(raw) > 2048 || strings.IndexFunc(raw, func(r rune) bool { return unicode.IsControl(r) || unicode.IsSpace(r) || r == '\\' }) >= 0 {
		return nil, ErrDestinationURL
	}
	u, err := url.Parse(raw)
	if err != nil || (u.Scheme != "http" && u.Scheme != "https") || u.Opaque != "" || u.Hostname() == "" ||
		u.User != nil || u.RawQuery != "" || u.ForceQuery || strings.Contains(raw, "#") ||
		strings.IndexFunc(u.Path, func(r rune) bool { return unicode.IsControl(r) || r == '\\' }) >= 0 ||
		strings.Contains(u.Host, "%") {
		return nil, ErrDestinationURL
	}
	for segment := range strings.SplitSeq(u.Path, "/") {
		if segment == "." || segment == ".." {
			return nil, ErrDestinationURL
		}
	}
	return u, nil
}

func origin(u *url.URL) string {
	port := u.Port()
	if port == "" {
		port = defaultPort(u.Scheme)
	}
	return u.Scheme + "://" + net.JoinHostPort(strings.ToLower(u.Hostname()), port)
}

func defaultPort(scheme string) string {
	if scheme == "https" {
		return "443"
	}
	return "80"
}
