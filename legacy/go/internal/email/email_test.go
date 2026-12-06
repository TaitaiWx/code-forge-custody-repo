package email

import (
	"strings"
	"testing"
)

// Pure-function UT for the email package. The actual SMTP send is mocked
// implicitly by the Enabled() short-circuit — we don't (and won't) spin up
// a fake SMTP server in unit tests. The high-value tests are on the
// message format (RFC compliance) and the display-name stripper (a
// regression there would make the SMTP MAIL FROM command 501-reject).

// --- Enabled() ---------------------------------------------------------

func TestEnabled_NilReceiver(t *testing.T) {
	// A nil *Sender must report disabled without panicking. notify.Service
	// holds a *Sender that may be nil when SMTP isn't configured; the call
	// site `if s.Enabled() { ... }` must work on the nil receiver.
	var s *Sender
	if s.Enabled() {
		t.Error("nil *Sender reported as enabled")
	}
}

func TestEnabled_EmptyConfig(t *testing.T) {
	s := New(Config{})
	if s.Enabled() {
		t.Error("empty config: should be disabled")
	}
}

func TestEnabled_HostOnly(t *testing.T) {
	// Host set, but From empty — still disabled (we'd have no MAIL FROM
	// header). A regression that allowed this would generate malformed
	// emails that some servers 501-reject silently.
	s := New(Config{Host: "smtp.example.com", Port: 587})
	if s.Enabled() {
		t.Error("Host without From: should be disabled")
	}
}

func TestEnabled_FromOnly(t *testing.T) {
	s := New(Config{From: "noreply@x.com"})
	if s.Enabled() {
		t.Error("From without Host: should be disabled")
	}
}

func TestEnabled_FullyConfigured(t *testing.T) {
	s := New(Config{Host: "smtp.example.com", Port: 587, From: "noreply@x.com"})
	if !s.Enabled() {
		t.Error("fully-configured sender: should be enabled")
	}
}

// --- Send safety (disabled / no recipients) ---------------------------

func TestSend_DisabledIsNoOp(t *testing.T) {
	s := New(Config{})
	if err := s.Send([]string{"u@x.com"}, "subj", "body"); err != nil {
		t.Errorf("disabled Send returned error: %v (should be nil no-op)", err)
	}
}

func TestSend_EnabledButNoRecipients(t *testing.T) {
	s := New(Config{Host: "smtp.example.com", Port: 587, From: "noreply@x.com"})
	err := s.Send(nil, "subj", "body")
	if err == nil {
		t.Error("enabled Send with no recipients: should error, not silently succeed")
	}
	if !strings.Contains(err.Error(), "recipient") {
		t.Errorf("error message not actionable: %v", err)
	}
}

// --- buildMessage: RFC formatting ------------------------------------

func TestBuildMessage_HeaderShape(t *testing.T) {
	msg := buildMessage("noreply@x.com", []string{"u@y.com"}, "Hi", "body")
	s := string(msg)
	required := []string{
		"From: noreply@x.com\r\n",
		"To: u@y.com\r\n",
		"Subject: Hi\r\n",
		"MIME-Version: 1.0\r\n",
		"Content-Type: text/plain; charset=UTF-8\r\n",
		"\r\n", // blank line separating headers from body
		"body",
	}
	for _, r := range required {
		if !strings.Contains(s, r) {
			t.Errorf("missing in message: %q\nfull message:\n%s", r, s)
		}
	}
}

func TestBuildMessage_MultipleRecipients(t *testing.T) {
	msg := buildMessage("from@x", []string{"a@x", "b@x", "c@x"}, "subj", "body")
	if !strings.Contains(string(msg), "To: a@x, b@x, c@x\r\n") {
		t.Errorf("multi-recipient To header malformed:\n%s", msg)
	}
}

func TestBuildMessage_HeadersUseCRLF(t *testing.T) {
	// SMTP requires CRLF line endings. A regression that used \n alone
	// would cause servers to fold headers incorrectly or reject the
	// message.
	msg := buildMessage("a@x", []string{"b@x"}, "s", "body")
	s := string(msg)
	if strings.Contains(s, "From:") && !strings.Contains(s, "From: a@x\r\n") {
		t.Error("From header doesn't end in CRLF — non-compliant")
	}
	// Body separation requires a blank CRLF line, not just \n.
	if !strings.Contains(s, "\r\n\r\nbody") {
		t.Error("header/body boundary missing CRLF CRLF")
	}
}

// --- stripDisplayName --------------------------------------------------

func TestStripDisplayName(t *testing.T) {
	cases := []struct{ in, want string }{
		// Display-name forms: "Name <addr>" → "addr".
		{"forged <noreply@example.com>", "noreply@example.com"},
		{"Some Body <alice@x.com>", "alice@x.com"},
		// Plain addresses unchanged.
		{"alice@x.com", "alice@x.com"},
		{"", ""},
		// Malformed: lone "<" without closing ">". Implementation falls
		// back to returning the original — protect against panic, that's
		// the actual contract.
		{"weird <unclosed", "weird <unclosed"},
		// No leading display name but with extra whitespace.
		{"  alice@x.com  ", "  alice@x.com  "},
	}
	for _, c := range cases {
		got := stripDisplayName(c.in)
		if got != c.want {
			t.Errorf("stripDisplayName(%q) = %q, want %q", c.in, got, c.want)
		}
	}
}

// --- New: round-trip the config ---------------------------------------

func TestNew_RetainsConfig(t *testing.T) {
	cfg := Config{
		Host: "smtp.example.com", Port: 465,
		Username: "u", Password: "p",
		From: "noreply@x.com", UseTLS: true,
	}
	s := New(cfg)
	if s.cfg.Port != 465 {
		t.Errorf("Port lost: %d", s.cfg.Port)
	}
	if !s.cfg.UseTLS {
		t.Error("UseTLS lost")
	}
}
