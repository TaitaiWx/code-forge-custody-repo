package ldap

import (
	"crypto/rand"
	"crypto/rsa"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"errors"
	"math/big"
	"net"
	"strings"
	"sync"
	"testing"
	"time"

	ber "github.com/go-asn1-ber/asn1-ber"
	ldp "github.com/go-ldap/ldap/v3"
)

// fakeDirectory is a minimal in-process LDAP v3 server speaking the real
// wire protocol (BER over TCP), so Authenticate is exercised exactly as it
// runs against OpenLDAP / AD: simple Bind, Search (and/or/not/equality/
// present filters, size limit), StartTLS extended operation, and ldaps.
type fakeDirectory struct {
	t       *testing.T
	ln      net.Listener
	tlsConf *tls.Config
	pool    *x509.CertPool
	ldaps   bool

	mu             sync.Mutex
	entries        []fakeEntry
	allowAnonymous bool
	// binds records every successful or failed bind as "dn|tls" so tests
	// can assert passwords never cross the wire in clear text.
	binds []string
}

type fakeEntry struct {
	dn       string
	password string
	attrs    map[string][]string // attribute names are matched case-insensitively
}

const (
	svcDN   = "cn=forged-svc,ou=services,dc=corp,dc=example"
	svcPass = "svc-secret"
	baseDN  = "ou=people,dc=corp,dc=example"
)

func defaultEntries() []fakeEntry {
	return []fakeEntry{
		{dn: svcDN, password: svcPass, attrs: map[string][]string{"cn": {"forged-svc"}}},
		{dn: "uid=alice," + baseDN, password: "alice-pw", attrs: map[string][]string{
			"uid": {"alice"}, "mail": {"alice@corp.example"}, "displayName": {"Alice Liddell"},
			"objectClass": {"inetOrgPerson"}, "sAMAccountName": {"ALICE"}, "userPrincipalName": {"alice@ad.corp.example"},
		}},
		{dn: "uid=bob," + baseDN, password: "bob-pw", attrs: map[string][]string{
			"uid": {"bob"}, "objectClass": {"inetOrgPerson"}, "departmentNumber": {"eng"},
		}},
		{dn: "uid=carol," + baseDN, password: "carol-pw", attrs: map[string][]string{
			"uid": {"carol"}, "mail": {"carol@corp.example"}, "objectClass": {"inetOrgPerson"}, "departmentNumber": {"eng"},
		}},
		{dn: "uid=dave," + baseDN, password: "dave-pw", attrs: map[string][]string{
			"uid": {"dave"}, "objectClass": {"inetOrgPerson"}, "departmentNumber": {"eng"},
		}},
		// Same mail as alice in another OU — two matches for (mail=...).
		{dn: "uid=alice2,ou=contractors,dc=corp,dc=example", password: "x", attrs: map[string][]string{
			"uid": {"alice2"}, "mail": {"shared@corp.example"}, "objectClass": {"inetOrgPerson"},
		}},
		{dn: "uid=alice3," + baseDN, password: "x", attrs: map[string][]string{
			"uid": {"alice3"}, "mail": {"shared@corp.example"}, "objectClass": {"inetOrgPerson"},
		}},
	}
}

// newFakeDirectory starts the server. ldaps=true wraps the listener in TLS.
func newFakeDirectory(t *testing.T, ldaps bool) *fakeDirectory {
	t.Helper()
	cert, pool := selfSignedCert(t)
	d := &fakeDirectory{
		t:       t,
		tlsConf: &tls.Config{Certificates: []tls.Certificate{cert}, MinVersion: tls.VersionTLS12},
		pool:    pool,
		ldaps:   ldaps,
		entries: defaultEntries(),
	}
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	if ldaps {
		ln = tls.NewListener(ln, d.tlsConf)
	}
	d.ln = ln
	t.Cleanup(func() { ln.Close() })
	go d.serve()
	return d
}

func (d *fakeDirectory) url() string {
	if d.ldaps {
		return "ldaps://" + d.ln.Addr().String()
	}
	return "ldap://" + d.ln.Addr().String()
}

func (d *fakeDirectory) config() Config {
	return Config{
		URL:            d.url(),
		BindDN:         svcDN,
		BindPassword:   svcPass,
		UserSearchBase: baseDN,
		UserFilter:     "(&(objectClass=inetOrgPerson)(uid=%s))",
		RootCAs:        d.pool,
	}
}

func (d *fakeDirectory) bindLog() []string {
	d.mu.Lock()
	defer d.mu.Unlock()
	return append([]string(nil), d.binds...)
}

func selfSignedCert(t *testing.T) (tls.Certificate, *x509.CertPool) {
	t.Helper()
	key, err := rsa.GenerateKey(rand.Reader, 2048)
	if err != nil {
		t.Fatal(err)
	}
	tmpl := &x509.Certificate{
		SerialNumber:          big.NewInt(1),
		Subject:               pkix.Name{CommonName: "ldap.test"},
		NotBefore:             time.Now().Add(-time.Hour),
		NotAfter:              time.Now().Add(time.Hour),
		IPAddresses:           []net.IP{net.ParseIP("127.0.0.1")},
		DNSNames:              []string{"localhost"},
		KeyUsage:              x509.KeyUsageDigitalSignature | x509.KeyUsageKeyEncipherment | x509.KeyUsageCertSign,
		ExtKeyUsage:           []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
		IsCA:                  true,
		BasicConstraintsValid: true,
	}
	der, err := x509.CreateCertificate(rand.Reader, tmpl, tmpl, &key.PublicKey, key)
	if err != nil {
		t.Fatal(err)
	}
	leaf, _ := x509.ParseCertificate(der)
	pool := x509.NewCertPool()
	pool.AddCert(leaf)
	return tls.Certificate{Certificate: [][]byte{der}, PrivateKey: key, Leaf: leaf}, pool
}

func (d *fakeDirectory) serve() {
	for {
		c, err := d.ln.Accept()
		if err != nil {
			return
		}
		go d.handle(c)
	}
}

// LDAP protocol op tags (RFC 4511 §4.2+).
const (
	opBindRequest     = 0
	opBindResponse    = 1
	opUnbindRequest   = 2
	opSearchRequest   = 3
	opSearchEntry     = 4
	opSearchDone      = 5
	opExtendedRequest = 23
	opExtendedResp    = 24
	startTLSOID       = "1.3.6.1.4.1.1466.20037"
)

func (d *fakeDirectory) handle(c net.Conn) {
	defer func() { c.Close() }()
	_, isTLS := c.(*tls.Conn)
	boundDN := ""
	for {
		p, err := ber.ReadPacket(c)
		if err != nil || len(p.Children) < 2 {
			return
		}
		msgID, _ := p.Children[0].Value.(int64)
		op := p.Children[1]
		switch op.Tag {
		case opBindRequest:
			dn := str(op.Children[1])
			pw := str(op.Children[2])
			code := ldp.LDAPResultInvalidCredentials
			d.mu.Lock()
			d.binds = append(d.binds, dn+"|"+map[bool]string{true: "tls", false: "plain"}[isTLS])
			for _, e := range d.entries {
				if strings.EqualFold(e.dn, dn) && pw != "" && e.password == pw {
					code = ldp.LDAPResultSuccess
				}
			}
			d.mu.Unlock()
			if code == ldp.LDAPResultSuccess {
				boundDN = dn
			}
			write(c, result(msgID, opBindResponse, code))
		case opSearchRequest:
			d.search(c, msgID, op, boundDN)
		case opExtendedRequest:
			if str(op.Children[0]) != startTLSOID || isTLS {
				write(c, result(msgID, opExtendedResp, ldp.LDAPResultProtocolError))
				continue
			}
			write(c, result(msgID, opExtendedResp, ldp.LDAPResultSuccess))
			tc := tls.Server(c, d.tlsConf)
			if err := tc.Handshake(); err != nil {
				return
			}
			c, isTLS = tc, true
		case opUnbindRequest:
			return
		default:
			write(c, result(msgID, opExtendedResp, ldp.LDAPResultUnwillingToPerform))
		}
	}
}

func (d *fakeDirectory) search(c net.Conn, msgID int64, op *ber.Packet, boundDN string) {
	d.mu.Lock()
	anon := d.allowAnonymous
	entries := d.entries
	d.mu.Unlock()
	if boundDN == "" && !anon {
		write(c, result(msgID, opSearchDone, ldp.LDAPResultInsufficientAccessRights))
		return
	}
	base := strings.ToLower(str(op.Children[0]))
	sizeLimit, _ := op.Children[3].Value.(int64)
	filter := op.Children[6]
	var want []string
	for _, a := range op.Children[7].Children {
		want = append(want, str(a))
	}

	sent := 0
	for _, e := range entries {
		if !strings.HasSuffix(strings.ToLower(e.dn), base) || !matches(filter, e) {
			continue
		}
		if sizeLimit > 0 && int64(sent) >= sizeLimit {
			write(c, result(msgID, opSearchDone, ldp.LDAPResultSizeLimitExceeded))
			return
		}
		write(c, entryPacket(msgID, e, want))
		sent++
	}
	write(c, result(msgID, opSearchDone, ldp.LDAPResultSuccess))
}

func (e fakeEntry) values(attr string) []string {
	for k, v := range e.attrs {
		if strings.EqualFold(k, attr) {
			return v
		}
	}
	return nil
}

// matches evaluates the RFC 4511 Filter CHOICE subset the backend uses.
func matches(f *ber.Packet, e fakeEntry) bool {
	switch f.Tag {
	case 0: // and
		for _, c := range f.Children {
			if !matches(c, e) {
				return false
			}
		}
		return true
	case 1: // or
		for _, c := range f.Children {
			if matches(c, e) {
				return true
			}
		}
		return false
	case 2: // not
		return !matches(f.Children[0], e)
	case 3: // equalityMatch
		want := str(f.Children[1])
		for _, v := range e.values(str(f.Children[0])) {
			if strings.EqualFold(v, want) {
				return true
			}
		}
		return false
	case 7: // present
		return len(e.values(str(f))) > 0
	}
	return false
}

func str(p *ber.Packet) string { return p.Data.String() }

func result(msgID int64, tag ber.Tag, code int) *ber.Packet {
	p := ber.Encode(ber.ClassUniversal, ber.TypeConstructed, ber.TagSequence, nil, "LDAP Response")
	p.AppendChild(ber.NewInteger(ber.ClassUniversal, ber.TypePrimitive, ber.TagInteger, msgID, "MessageID"))
	r := ber.Encode(ber.ClassApplication, ber.TypeConstructed, tag, nil, "Result")
	r.AppendChild(ber.NewInteger(ber.ClassUniversal, ber.TypePrimitive, ber.TagEnumerated, int64(code), "resultCode"))
	r.AppendChild(ber.NewString(ber.ClassUniversal, ber.TypePrimitive, ber.TagOctetString, "", "matchedDN"))
	r.AppendChild(ber.NewString(ber.ClassUniversal, ber.TypePrimitive, ber.TagOctetString, "", "diagnosticMessage"))
	p.AppendChild(r)
	return p
}

func entryPacket(msgID int64, e fakeEntry, want []string) *ber.Packet {
	p := ber.Encode(ber.ClassUniversal, ber.TypeConstructed, ber.TagSequence, nil, "LDAP Response")
	p.AppendChild(ber.NewInteger(ber.ClassUniversal, ber.TypePrimitive, ber.TagInteger, msgID, "MessageID"))
	r := ber.Encode(ber.ClassApplication, ber.TypeConstructed, opSearchEntry, nil, "SearchResultEntry")
	r.AppendChild(ber.NewString(ber.ClassUniversal, ber.TypePrimitive, ber.TagOctetString, e.dn, "objectName"))
	attrs := ber.Encode(ber.ClassUniversal, ber.TypeConstructed, ber.TagSequence, nil, "attributes")
	for _, name := range want {
		vals := e.values(name)
		if len(vals) == 0 {
			continue
		}
		a := ber.Encode(ber.ClassUniversal, ber.TypeConstructed, ber.TagSequence, nil, "attribute")
		a.AppendChild(ber.NewString(ber.ClassUniversal, ber.TypePrimitive, ber.TagOctetString, name, "type"))
		set := ber.Encode(ber.ClassUniversal, ber.TypeConstructed, ber.TagSet, nil, "vals")
		for _, v := range vals {
			set.AppendChild(ber.NewString(ber.ClassUniversal, ber.TypePrimitive, ber.TagOctetString, v, "value"))
		}
		a.AppendChild(set)
		attrs.AppendChild(a)
	}
	r.AppendChild(attrs)
	p.AppendChild(r)
	return p
}

func write(c net.Conn, p *ber.Packet) { _, _ = c.Write(p.Bytes()) }

// ---------------- tests ----------------

func TestEnabled(t *testing.T) {
	full := Config{URL: "ldap://x", UserSearchBase: "dc=x", UserFilter: "(uid=%s)"}
	if !full.Enabled() {
		t.Error("full config not enabled")
	}
	for _, c := range []Config{{}, {URL: "ldap://x", UserSearchBase: "dc=x"}, {URL: "ldap://x", UserFilter: "(uid=%s)"}, {UserSearchBase: "dc=x", UserFilter: "(uid=%s)"}} {
		if c.Enabled() {
			t.Errorf("%+v should be disabled", c)
		}
	}
}

func TestAuthenticate_Success(t *testing.T) {
	d := newFakeDirectory(t, false)
	u, err := Authenticate(d.config(), "alice", "alice-pw")
	if err != nil {
		t.Fatalf("Authenticate: %v", err)
	}
	want := User{DN: "uid=alice," + baseDN, Username: "alice", Email: "alice@corp.example", Name: "Alice Liddell"}
	if *u != want {
		t.Errorf("user = %+v, want %+v", *u, want)
	}
	if log := d.bindLog(); len(log) != 2 || !strings.HasPrefix(log[0], svcDN) || !strings.HasPrefix(log[1], want.DN) {
		t.Errorf("bind sequence = %v, want service bind then user bind", log)
	}
}

func TestAuthenticate_ActiveDirectoryStyleAttributes(t *testing.T) {
	d := newFakeDirectory(t, false)
	cfg := d.config()
	cfg.UserFilter = "(sAMAccountName=%s)"
	cfg.UsernameAttr = "sAMAccountName"
	cfg.EmailAttr = "userPrincipalName"
	cfg.NameAttr = "cn"
	u, err := Authenticate(cfg, "alice", "alice-pw")
	if err != nil {
		t.Fatal(err)
	}
	if u.Username != "ALICE" || u.Email != "alice@ad.corp.example" || u.Name != "" {
		t.Errorf("user = %+v", u)
	}
}

func TestAuthenticate_MissingUsernameAttrFallsBackToLogin(t *testing.T) {
	d := newFakeDirectory(t, false)
	cfg := d.config()
	cfg.UsernameAttr = "employeeNumber"
	u, err := Authenticate(cfg, "bob", "bob-pw")
	if err != nil {
		t.Fatal(err)
	}
	if u.Username != "bob" || u.Email != "" {
		t.Errorf("user = %+v", u)
	}
}

func TestAuthenticate_AnonymousSearch(t *testing.T) {
	d := newFakeDirectory(t, false)
	cfg := d.config()
	cfg.BindDN, cfg.BindPassword = "", ""
	if _, err := Authenticate(cfg, "alice", "alice-pw"); err == nil || !strings.Contains(err.Error(), "search") {
		t.Errorf("anonymous search against a locked directory: err = %v", err)
	}
	d.mu.Lock()
	d.allowAnonymous = true
	d.mu.Unlock()
	if _, err := Authenticate(cfg, "alice", "alice-pw"); err != nil {
		t.Errorf("anonymous search allowed: %v", err)
	}
}

func TestAuthenticate_Failures(t *testing.T) {
	d := newFakeDirectory(t, false)
	cases := []struct {
		name, login, password string
		mutate                func(*Config)
		want                  string
	}{
		{name: "wrong password", login: "alice", password: "nope", want: "invalid credentials"},
		{name: "unknown user", login: "mallory", password: "x", want: "user not found"},
		{name: "empty password", login: "alice", password: "", want: "empty password"},
		{name: "not configured", login: "alice", password: "x", want: "not configured",
			mutate: func(c *Config) { c.URL = "" }},
		{name: "bad service password", login: "alice", password: "alice-pw", want: "service bind",
			mutate: func(c *Config) { c.BindPassword = "wrong" }},
		{name: "filter wildcard injection", login: "*", password: "alice-pw", want: "user not found"},
		{name: "filter syntax injection", login: "alice)(uid=*", password: "alice-pw", want: "user not found"},
		{name: "two matches", login: "shared@corp.example", password: "x", want: "more than one",
			mutate: func(c *Config) { c.UserFilter = "(mail=%s)"; c.UserSearchBase = "dc=corp,dc=example" }},
		{name: "size limit exceeded", login: "eng", password: "x", want: "more than one",
			mutate: func(c *Config) { c.UserFilter = "(departmentNumber=%s)" }},
		{name: "bad filter", login: "alice", password: "x", want: "search",
			mutate: func(c *Config) { c.UserFilter = "uid=%s(" }},
		{name: "unreachable", login: "alice", password: "x", want: "dial",
			mutate: func(c *Config) { c.URL = "ldap://127.0.0.1:1" }},
		{name: "bad URL", login: "alice", password: "x", want: "",
			mutate: func(c *Config) { c.URL = "ldap://[::1" }},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			cfg := d.config()
			if c.mutate != nil {
				c.mutate(&cfg)
			}
			u, err := Authenticate(cfg, c.login, c.password)
			if err == nil || !strings.Contains(err.Error(), c.want) {
				t.Errorf("err = %v (user %+v), want %q", err, u, c.want)
			}
		})
	}
	if _, err := Authenticate(d.config(), "alice", "nope"); !errors.Is(err, ErrInvalidCredentials) {
		t.Errorf("wrong password should be ErrInvalidCredentials, got %v", err)
	}
}

func TestAuthenticate_LDAPS(t *testing.T) {
	d := newFakeDirectory(t, true)
	cfg := d.config()
	if !strings.HasPrefix(cfg.URL, "ldaps://") {
		t.Fatalf("url = %s", cfg.URL)
	}
	if _, err := Authenticate(cfg, "alice", "alice-pw"); err != nil {
		t.Fatalf("ldaps with trusted CA: %v", err)
	}
	for _, b := range d.bindLog() {
		if !strings.HasSuffix(b, "|tls") {
			t.Errorf("bind over plaintext: %s", b)
		}
	}

	cfg.RootCAs = nil
	if _, err := Authenticate(cfg, "alice", "alice-pw"); err == nil || !strings.Contains(err.Error(), "certificate") {
		t.Errorf("untrusted cert accepted: %v", err)
	}
	cfg.InsecureSkipTLSVerify = true
	if _, err := Authenticate(cfg, "alice", "alice-pw"); err != nil {
		t.Errorf("InsecureSkipTLSVerify: %v", err)
	}
}

// StartTLS used to fail unconditionally unless InsecureSkipTLSVerify was
// set: the tls.Config had no ServerName, and tls.Client refuses to verify
// a certificate without one.
func TestAuthenticate_StartTLS(t *testing.T) {
	d := newFakeDirectory(t, false)
	cfg := d.config()
	cfg.StartTLS = true
	if _, err := Authenticate(cfg, "alice", "alice-pw"); err != nil {
		t.Fatalf("StartTLS with trusted CA: %v", err)
	}
	log := d.bindLog()
	if len(log) != 2 {
		t.Fatalf("binds = %v", log)
	}
	for _, b := range log {
		if !strings.HasSuffix(b, "|tls") {
			t.Errorf("credentials sent before TLS was established: %s", b)
		}
	}

	cfg.RootCAs = nil
	if _, err := Authenticate(cfg, "alice", "alice-pw"); err == nil || !strings.Contains(err.Error(), "starttls") {
		t.Errorf("StartTLS with untrusted cert: err = %v", err)
	}
}
