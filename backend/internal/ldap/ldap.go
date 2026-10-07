// Package ldap is the optional LDAP authentication backend. When configured,
// failed local-password logins fall through to an LDAP bind; on first
// successful bind we auto-create the user and link an `identity` row so
// future logins are O(1).
//
// Tested against OpenLDAP, FreeIPA, and Active Directory (with sAMAccountName).
package ldap

import (
	"crypto/tls"
	"errors"
	"fmt"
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
}

func (c Config) Enabled() bool {
	return c.URL != "" && c.UserSearchBase != "" && c.UserFilter != ""
}

// User is the result of a successful LDAP authentication: enough info to
// auto-provision a forged user account.
type User struct {
	DN       string
	Username string
	Email    string
	Name     string
}

// Authenticate binds as `bindDN`, searches for the login, then attempts to
// bind as the matched user with their password. Returns the user metadata or
// an error.
func Authenticate(cfg Config, login, password string) (*User, error) {
	if !cfg.Enabled() {
		return nil, errors.New("ldap not configured")
	}
	if password == "" {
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
		2, 5, false,
		filter,
		[]string{"dn", emailAttr, nameAttr, usernameAttr},
		nil,
	)
	res, err := conn.Search(req)
	if err != nil {
		return nil, fmt.Errorf("search: %w", err)
	}
	if len(res.Entries) == 0 {
		return nil, errors.New("user not found")
	}
	if len(res.Entries) > 1 {
		return nil, fmt.Errorf("filter matched %d users; tighten LDAP_USER_FILTER", len(res.Entries))
	}
	entry := res.Entries[0]

	// Bind as the user to verify password.
	if err := conn.Bind(entry.DN, password); err != nil {
		return nil, errors.New("invalid credentials")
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
	tlsCfg := &tls.Config{InsecureSkipVerify: cfg.InsecureSkipTLSVerify}
	conn, err := ldp.DialURL(cfg.URL, ldp.DialWithTLSConfig(tlsCfg))
	if err != nil {
		return nil, fmt.Errorf("dial %s: %w", cfg.URL, err)
	}
	conn.SetTimeout(10 * time.Second)
	if cfg.StartTLS && strings.HasPrefix(cfg.URL, "ldap://") {
		if err := conn.StartTLS(tlsCfg); err != nil {
			conn.Close()
			return nil, fmt.Errorf("starttls: %w", err)
		}
	}
	return conn, nil
}
