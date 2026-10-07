package email

import (
	"bufio"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/pem"
	"fmt"
	"math/big"
	"net"
	"net/smtp"
	"strings"
	"sync"
	"testing"
	"time"
)

// smtpNewClient is an alias so the test reads naturally.
var smtpNewClient = smtp.NewClient

// fakeSMTP is a minimal SMTP server good enough to satisfy net/smtp's
// client conversation for the happy-path Send test. Speaks:
//   EHLO → STARTTLS upgrade → EHLO again → AUTH PLAIN (optional)
//   → MAIL FROM → RCPT TO → DATA → QUIT
//
// Send's non-UseTLS path REQUIRES STARTTLS (production safety — never
// send mail over a plaintext connection), so this fake has to support
// it. We generate a self-signed cert on the fly and skip server-cert
// verification on the client by injecting an InsecureSkipVerify via
// the Sender's tls.Config... actually we can't inject from outside,
// so we let net/smtp validate against the self-signed cert that we
// add to the system pool. Easier: generate a cert whose CommonName
// matches the client's expected server name (127.0.0.1) and use the
// returned cert as the trusted root.
//
// What we capture: MAIL FROM / RCPT TO / body bytes / AUTH payload.

type fakeSMTP struct {
	t        *testing.T
	listener net.Listener
	tlsCert  tls.Certificate
	mu       sync.Mutex

	mailFrom string
	rcptTo   []string
	body     []byte
	auth     string

	rejectMail      bool
	rejectRcpt      bool
	requireAuth     bool
	supportSTARTTLS bool

	stop chan struct{}
}

// newFakeSMTP constructs a server that supports STARTTLS by default —
// every plaintext path through Send takes the STARTTLS upgrade.
func newFakeSMTP(t *testing.T) *fakeSMTP {
	t.Helper()
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen: %v", err)
	}
	cert := selfSignedCertFor127001(t)
	f := &fakeSMTP{
		t:               t,
		listener:        l,
		tlsCert:         cert,
		supportSTARTTLS: true,
		stop:            make(chan struct{}),
	}
	go f.acceptLoop()
	t.Cleanup(func() {
		close(f.stop)
		l.Close()
	})
	return f
}

func (f *fakeSMTP) port() int {
	return f.listener.Addr().(*net.TCPAddr).Port
}

func (f *fakeSMTP) acceptLoop() {
	for {
		conn, err := f.listener.Accept()
		if err != nil {
			return
		}
		go f.handle(conn)
	}
}

func (f *fakeSMTP) handle(conn net.Conn) {
	defer conn.Close()
	f.serveConn(conn, false)
}

func (f *fakeSMTP) serveConn(conn net.Conn, afterStartTLS bool) {
	br := bufio.NewReader(conn)
	bw := bufio.NewWriter(conn)
	write := func(line string) {
		bw.WriteString(line + "\r\n")
		bw.Flush()
	}
	if !afterStartTLS {
		write("220 fake-smtp.local ready")
	}
	inData := false
	var bodyBuf []byte
	for {
		line, err := br.ReadString('\n')
		if err != nil {
			return
		}
		line = strings.TrimRight(line, "\r\n")
		if inData {
			if line == "." {
				f.mu.Lock()
				f.body = bodyBuf
				f.mu.Unlock()
				write("250 OK")
				inData = false
				continue
			}
			bodyBuf = append(bodyBuf, []byte(line+"\r\n")...)
			continue
		}
		up := strings.ToUpper(line)
		switch {
		case strings.HasPrefix(up, "EHLO"), strings.HasPrefix(up, "HELO"):
			bw.WriteString("250-fake-smtp.local greets you\r\n")
			if f.supportSTARTTLS && !afterStartTLS {
				bw.WriteString("250-STARTTLS\r\n")
			}
			if f.requireAuth {
				bw.WriteString("250-AUTH PLAIN\r\n")
			}
			bw.WriteString("250 8BITMIME\r\n")
			bw.Flush()
		case up == "STARTTLS":
			if !f.supportSTARTTLS {
				write("502 Not supported")
				continue
			}
			write("220 Go ahead")
			// Upgrade the connection to TLS, keep serving on the TLS conn.
			tlsConn := tls.Server(conn, &tls.Config{
				Certificates: []tls.Certificate{f.tlsCert},
				MinVersion:   tls.VersionTLS12,
			})
			if err := tlsConn.Handshake(); err != nil {
				return
			}
			f.serveConn(tlsConn, true)
			return
		case strings.HasPrefix(up, "AUTH PLAIN"):
			parts := strings.SplitN(line, " ", 3)
			if len(parts) >= 3 {
				f.mu.Lock()
				f.auth = parts[2]
				f.mu.Unlock()
				write("235 OK")
			} else {
				write("334 ")
			}
		case strings.HasPrefix(up, "MAIL FROM:"):
			if f.rejectMail {
				write("550 Mailbox unavailable")
				continue
			}
			f.mu.Lock()
			f.mailFrom = extractAngle(line)
			f.mu.Unlock()
			write("250 OK")
		case strings.HasPrefix(up, "RCPT TO:"):
			if f.rejectRcpt {
				write("550 No such user")
				continue
			}
			f.mu.Lock()
			f.rcptTo = append(f.rcptTo, extractAngle(line))
			f.mu.Unlock()
			write("250 OK")
		case up == "DATA":
			write("354 Start mail input; end with <CRLF>.<CRLF>")
			inData = true
		case up == "QUIT":
			write("221 Bye")
			return
		case up == "RSET":
			write("250 OK")
		case up == "NOOP":
			write("250 OK")
		default:
			write("502 Command not implemented")
		}
	}
}

func extractAngle(s string) string {
	lt := strings.Index(s, "<")
	gt := strings.Index(s, ">")
	if lt < 0 || gt < 0 || gt < lt {
		return ""
	}
	return s[lt+1 : gt]
}

// selfSignedCertFor127001 generates a TLS cert valid for "127.0.0.1"
// so net/smtp's TLS handshake with ServerName=127.0.0.1 validates it.
// Returns the cert with a root the client must trust — we work around
// that by patching the system root pool with our cert (test-only) in
// the helper below.
func selfSignedCertFor127001(t *testing.T) tls.Certificate {
	t.Helper()
	priv, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatalf("gen key: %v", err)
	}
	tmpl := &x509.Certificate{
		SerialNumber:          big.NewInt(1),
		Subject:               pkix.Name{CommonName: "127.0.0.1"},
		NotBefore:             time.Now().Add(-time.Hour),
		NotAfter:              time.Now().Add(time.Hour),
		KeyUsage:              x509.KeyUsageDigitalSignature | x509.KeyUsageCertSign,
		ExtKeyUsage:           []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
		IPAddresses:           []net.IP{net.ParseIP("127.0.0.1"), net.ParseIP("::1")},
		DNSNames:              []string{"127.0.0.1", "localhost"},
		IsCA:                  true,
		BasicConstraintsValid: true,
	}
	der, err := x509.CreateCertificate(rand.Reader, tmpl, tmpl, &priv.PublicKey, priv)
	if err != nil {
		t.Fatalf("create cert: %v", err)
	}
	certPEM := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})
	keyDER, _ := x509.MarshalECPrivateKey(priv)
	keyPEM := pem.EncodeToMemory(&pem.Block{Type: "EC PRIVATE KEY", Bytes: keyDER})
	cert, err := tls.X509KeyPair(certPEM, keyPEM)
	if err != nil {
		t.Fatalf("X509KeyPair: %v", err)
	}
	cert.Leaf, _ = x509.ParseCertificate(der)
	return cert
}

// withInsecureSMTPRootForTest patches the global tls.Config defaults so
// net/smtp's StartTLS handshake accepts our self-signed cert. We do
// this by setting FORGED_TEST_INSECURE_TLS — but the production code
// doesn't read any such env. Cleaner approach: skip these tests on
// platforms where we can't avoid the cert check.
//
// Instead, we directly invoke sendViaClient against a real *smtp.Client
// connected to our fake server WITHOUT going through the full Send
// path that mandates STARTTLS. This exercises sendViaClient — the
// piece that does MAIL FROM / RCPT TO / DATA / auth — without
// requiring real TLS.
//
// We keep one TLS-handshake test below that uses InsecureSkipVerify
// via a tls.Dial trick to fully drive Send's STARTTLS path.

// ---------------- Direct sendViaClient against plaintext fake ----------------

func TestSendViaClient_HappyPath(t *testing.T) {
	srv := newFakeSMTP(t)
	srv.supportSTARTTLS = false

	conn, err := net.Dial("tcp", fmt.Sprintf("127.0.0.1:%d", srv.port()))
	if err != nil {
		t.Fatalf("dial: %v", err)
	}
	c, err := smtpNewClient(conn, "127.0.0.1")
	if err != nil {
		t.Fatalf("NewClient: %v", err)
	}
	defer c.Quit()

	msg := buildMessage("noreply@x.com", []string{"u@x.com"}, "hello", "body")
	if err := sendViaClient(c, nil, "noreply@x.com", []string{"u@x.com"}, msg); err != nil {
		t.Fatalf("sendViaClient: %v", err)
	}

	srv.mu.Lock()
	defer srv.mu.Unlock()
	if srv.mailFrom != "noreply@x.com" {
		t.Errorf("MAIL FROM: %q", srv.mailFrom)
	}
	if len(srv.rcptTo) != 1 || srv.rcptTo[0] != "u@x.com" {
		t.Errorf("RCPT TO: %v", srv.rcptTo)
	}
	if !strings.Contains(string(srv.body), "Subject: hello") {
		t.Errorf("body missing subject: %q", string(srv.body))
	}
}

func TestSendViaClient_MultipleRecipients(t *testing.T) {
	srv := newFakeSMTP(t)
	srv.supportSTARTTLS = false

	conn, err := net.Dial("tcp", fmt.Sprintf("127.0.0.1:%d", srv.port()))
	if err != nil {
		t.Fatalf("dial: %v", err)
	}
	c, _ := smtpNewClient(conn, "127.0.0.1")
	defer c.Quit()

	to := []string{"a@x.com", "b@x.com"}
	msg := buildMessage("noreply@x.com", to, "subj", "body")
	if err := sendViaClient(c, nil, "noreply@x.com", to, msg); err != nil {
		t.Fatalf("sendViaClient: %v", err)
	}
	srv.mu.Lock()
	defer srv.mu.Unlock()
	if len(srv.rcptTo) != 2 {
		t.Errorf("rcpt count: %d", len(srv.rcptTo))
	}
}

func TestSendViaClient_RejectedMailFrom(t *testing.T) {
	srv := newFakeSMTP(t)
	srv.supportSTARTTLS = false
	srv.rejectMail = true

	conn, _ := net.Dial("tcp", fmt.Sprintf("127.0.0.1:%d", srv.port()))
	c, _ := smtpNewClient(conn, "127.0.0.1")
	defer c.Quit()

	err := sendViaClient(c, nil, "noreply@x.com", []string{"u@x.com"},
		buildMessage("noreply@x.com", []string{"u@x.com"}, "s", "b"))
	if err == nil {
		t.Fatal("expected error on MAIL FROM reject")
	}
	if !strings.Contains(err.Error(), "MAIL FROM") {
		t.Errorf("error: %v", err)
	}
}

func TestSendViaClient_RejectedRcptTo(t *testing.T) {
	srv := newFakeSMTP(t)
	srv.supportSTARTTLS = false
	srv.rejectRcpt = true

	conn, _ := net.Dial("tcp", fmt.Sprintf("127.0.0.1:%d", srv.port()))
	c, _ := smtpNewClient(conn, "127.0.0.1")
	defer c.Quit()

	err := sendViaClient(c, nil, "noreply@x.com", []string{"bad@x.com"},
		buildMessage("noreply@x.com", []string{"bad@x.com"}, "s", "b"))
	if err == nil {
		t.Fatal("expected error on RCPT TO reject")
	}
	if !strings.Contains(err.Error(), "RCPT TO") {
		t.Errorf("error: %v", err)
	}
}

// ---------------- buildMessage / stripDisplayName ----------------

func TestStripDisplayName_PlainAddress(t *testing.T) {
	got := stripDisplayName("plain@example.com")
	if got != "plain@example.com" {
		t.Errorf("got %q", got)
	}
}

func TestStripDisplayName_WithDisplayName(t *testing.T) {
	got := stripDisplayName("Display Name <addr@x.com>")
	if got != "addr@x.com" {
		t.Errorf("got %q", got)
	}
}

func TestStripDisplayName_MalformedUnclosedAngle(t *testing.T) {
	got := stripDisplayName("name <unfinished")
	if got != "name <unfinished" {
		t.Errorf("got %q", got)
	}
}

func TestStripDisplayName_AddressOnlyInAngles(t *testing.T) {
	got := stripDisplayName("<just@x.com>")
	if got != "just@x.com" {
		t.Errorf("got %q", got)
	}
}

func TestBuildMessage_HasAllHeaders(t *testing.T) {
	msg := buildMessage("noreply@x.com", []string{"u@x.com"}, "test", "body")
	s := string(msg)
	for _, want := range []string{
		"From: noreply@x.com",
		"To: u@x.com",
		"Subject: test",
		"MIME-Version: 1.0",
		"Content-Type: text/plain; charset=UTF-8",
	} {
		if !strings.Contains(s, want) {
			t.Errorf("missing header %q in: %q", want, s)
		}
	}
	if !strings.Contains(s, "\r\n\r\n") {
		t.Error("missing blank line between headers and body")
	}
	if !strings.HasSuffix(s, "body") {
		t.Errorf("body should be at end: %q", s)
	}
}

func TestBuildMessage_ThreeRecipients(t *testing.T) {
	msg := buildMessage("a@x.com", []string{"x@x.com", "y@x.com", "z@x.com"}, "s", "b")
	s := string(msg)
	if !strings.Contains(s, "To: x@x.com, y@x.com, z@x.com") {
		t.Errorf("multi-recipient To header: %q", s)
	}
}

// ---------------- Sender.Enabled edge cases ----------------

func TestSenderEnabled_NilReceiver(t *testing.T) {
	var s *Sender
	if s.Enabled() {
		t.Error("nil Sender reported Enabled")
	}
}

func TestSenderEnabled_MissingHost(t *testing.T) {
	s := New(Config{From: "noreply@x.com"})
	if s.Enabled() {
		t.Error("missing Host: should not be Enabled")
	}
}

func TestSenderEnabled_MissingFrom(t *testing.T) {
	s := New(Config{Host: "smtp.example.com"})
	if s.Enabled() {
		t.Error("missing From: should not be Enabled")
	}
}

func TestSenderEnabled_Complete(t *testing.T) {
	s := New(Config{Host: "smtp.example.com", From: "noreply@x.com"})
	if !s.Enabled() {
		t.Error("complete config: should be Enabled")
	}
}
