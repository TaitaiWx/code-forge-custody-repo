// Package ldap is the optional LDAP authentication backend. When configured,
// failed local-password logins fall through to an LDAP bind; on first
// successful bind we auto-create the user and link an `identity` row so
// future logins are O(1).
//
// Tested against OpenLDAP, FreeIPA, and Active Directory (with sAMAccountName).
package ldap

import (
	"crypto/tls"
	"crypto/x509"
	"errors"
	"fmt"
	"net"
	"net/netip"
	"net/url"
	"strconv"
	"strings"
	"time"

	ldp "github.com/go-ldap/ldap/v3"
)

type Config struct {
	URL                   string // ldap://host:389 or ldaps://host:636
	BindDN                string // service-account DN for the user search
	BindPassword          string
	UserSearchBase        string // e.g. ou=users,dc=example,dc=com
	UserFilter            string // e.g. (uid=%s)  or  (sAMAccountName=%s)  — %s = login
	EmailAttr             string // default "mail"
	NameAttr              string // default "displayName"
	UsernameAttr          string // default "uid" (for stable username derivation)
	StartTLS              bool
	InsecureSkipTLSVerify bool
	// RootCAs verifies the server certificate for ldaps:// and StartTLS.
	// nil uses the system pool; set it when the directory uses a private CA.
	RootCAs *x509.CertPool
}

// timeout bounds both the TCP dial and every LDAP request.
const timeout = 10 * time.Second

func (c Config) Enabled() bool {
	return c.URL != "" && c.UserSearchBase != "" && c.UserFilter != ""
}

// Issuer identifies the directory owning a Forge identity link. Keep the
// host and default-port normalization compatible with Rust during rollout.
func (c Config) Issuer() (string, error) {
	u, err := url.Parse(c.URL)
	if err != nil {
		return "", errors.New("invalid LDAP URL")
	}
	scheme := strings.ToLower(u.Scheme)
	if (scheme != "ldap" && scheme != "ldaps") || u.Hostname() == "" || u.User != nil ||
		u.RawQuery != "" || u.ForceQuery || u.Fragment != "" || (u.Path != "" && u.Path != "/") {
		return "", errors.New("LDAP URL must name an ldap:// or ldaps:// server")
	}
	port := u.Port()
	if port == "" {
		port = "389"
		if scheme == "ldaps" {
			port = "636"
		}
	} else {
		n, err := strconv.ParseUint(port, 10, 16)
		if err != nil || n == 0 {
			return "", errors.New("invalid LDAP server port")
		}
		port = strconv.FormatUint(n, 10)
	}
	host := strings.ToLower(u.Hostname())
	if address, err := netip.ParseAddr(host); err == nil {
		host = address.String()
	}
	return scheme + "://" + net.JoinHostPort(host, port), nil
}

// User is the result of a successful LDAP authentication: enough info to
// auto-provision a forged user account.
type User struct {
	DN       string
	Username string
	Email    string
	Name     string
}

// ErrInvalidCredentials is returned when the user exists but the password
// bind fails.
var ErrInvalidCredentials = errors.New("invalid credentials")

var errAmbiguousFilter = errors.New("filter matched more than one user; tighten LDAP_USER_FILTER")

// Authenticate binds as `bindDN`, searches for the login, then attempts to
// bind as the matched user with their password. Returns the user metadata or
// an error.
func Authenticate(cfg Config, login, password string) (*User, error) {
	if !cfg.Enabled() {
		return nil, errors.New("ldap not configured")
	}
	if password == "" {
		// An empty password would turn the user bind into an
		// "unauthenticated bind" that many servers accept (RFC 4513 §5.1.2).
		return nil, errors.New("empty password")
	}
	conn, err := dial(cfg)
	if err != nil {
		return nil, err
	}
	defer conn.Close()

	if cfg.BindDN != "" {
		if err := conn.Bind(cfg.BindDN, cfg.BindPassword); err != nil {
			return nil, fmt.Errorf("service bind: %w", err)
		}
	}

	emailAttr := cfg.EmailAttr
	if emailAttr == "" {
		emailAttr = "mail"
	}
	nameAttr := cfg.NameAttr
	if nameAttr == "" {
		nameAttr = "displayName"
	}
	usernameAttr := cfg.UsernameAttr
	if usernameAttr == "" {
		usernameAttr = "uid"
	}

	filter := strings.ReplaceAll(cfg.UserFilter, "%s", ldp.EscapeFilter(login))
	req := ldp.NewSearchRequest(
		cfg.UserSearchBase,
		ldp.ScopeWholeSubtree, ldp.NeverDerefAliases,
		2, int(timeout/time.Second), false,
		filter,
		[]string{emailAttr, nameAttr, usernameAttr},
		nil,
	)
	res, err := conn.Search(req)
	if err != nil {
		// SizeLimit is 2 so an ambiguous filter is detected cheaply; the
		// server reports that as sizeLimitExceeded rather than returning
		// every match.
		if ldp.IsErrorWithCode(err, ldp.LDAPResultSizeLimitExceeded) || errors.Is(err, ldp.ErrSizeLimitExceeded) {
			return nil, errAmbiguousFilter
		}
		return nil, fmt.Errorf("search: %w", err)
	}
	if len(res.Entries) == 0 {
		return nil, errors.New("user not found")
	}
	if len(res.Entries) > 1 {
		return nil, errAmbiguousFilter
	}
	entry := res.Entries[0]

	// Bind as the user to verify password.
	if err := conn.Bind(entry.DN, password); err != nil {
		return nil, ErrInvalidCredentials
	}

	u := &User{
		DN:       entry.DN,
		Username: entry.GetAttributeValue(usernameAttr),
		Email:    entry.GetAttributeValue(emailAttr),
		Name:     entry.GetAttributeValue(nameAttr),
	}
	if u.Username == "" {
		u.Username = login
	}
	return u, nil
}

func dial(cfg Config) (*ldp.Conn, error) {
	u, err := url.Parse(cfg.URL)
	if err != nil {
		return nil, fmt.Errorf("parse %s: %w", cfg.URL, err)
	}
	// ServerName must be set explicitly: tls.Client (used by StartTLS)
	// refuses to verify a certificate without it.
	tlsCfg := &tls.Config{
		ServerName:         u.Hostname(),
		RootCAs:            cfg.RootCAs,
		InsecureSkipVerify: cfg.InsecureSkipTLSVerify,
		MinVersion:         tls.VersionTLS12,
	}
	conn, err := ldp.DialURL(cfg.URL,
		ldp.DialWithTLSConfig(tlsCfg),
		ldp.DialWithDialer(&net.Dialer{Timeout: timeout}))
	if err != nil {
		return nil, fmt.Errorf("dial %s: %w", cfg.URL, err)
	}
	conn.SetTimeout(timeout)
	if cfg.StartTLS && strings.EqualFold(u.Scheme, "ldap") {
		if err := conn.StartTLS(tlsCfg); err != nil {
			conn.Close()
			return nil, fmt.Errorf("starttls: %w", err)
		}
	}
	return conn, nil
}
