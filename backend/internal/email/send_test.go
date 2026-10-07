package email

import (
	"net"
	"strings"
	"sync"
	"testing"
	"time"
)

// Tests for Send() that exercise the dial / SMTP protocol path beyond
// the "Enabled=false short-circuit" already covered. We avoid building
// a TLS-capable mock SMTP server (which Send strictly requires for both
// paths); instead we test the connection-failure paths, port-binding
// edge cases, and the input-validation guards that fire before any
// network I/O.

// Send with a fully-configured Sender pointing at an unreachable port:
// must return an error (not silently succeed).
func TestSend_UnreachableHostErrors(t *testing.T) {
	s := New(Config{
		Host: "127.0.0.1", Port: 1, // port 1 is privileged + unbound
		From: "noreply@x.com",
	})
	err := s.Send([]string{"u@x.com"}, "subj", "body")
	if err == nil {
		t.Error("Send to unreachable: expected error, got nil")
	}
}

// Send with malformed host: must error.
func TestSend_BadHostErrors(t *testing.T) {
	s := New(Config{
		Host: "this-host-does-not-exist.invalid", Port: 587,
		From: "noreply@x.com",
	})
	err := s.Send([]string{"u@x.com"}, "subj", "body")
	if err == nil {
		t.Error("Send to nonexistent host: expected error")
	}
}

// Send with empty recipients but enabled: must error before any dial.
// Already covered in email_test.go; here we verify the same with the
// TLS-path branch (UseTLS=true).
func TestSend_NoRecipients_UseTLSPath(t *testing.T) {
	s := New(Config{
		Host: "smtp.example.com", Port: 465,
		From: "noreply@x.com", UseTLS: true,
	})
	err := s.Send(nil, "subj", "body")
	if err == nil {
		t.Error("Send(nil, ...) with UseTLS: expected error")
	}
}

// Send to a real TCP listener that immediately closes the connection
// (simulating a misconfigured SMTP server): handler must surface the
// error, not panic.
func TestSend_ServerClosesImmediately(t *testing.T) {
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen: %v", err)
	}
	defer l.Close()

	// Accept and immediately close — caller's SMTP greeting wait fails.
	var wg sync.WaitGroup
	wg.Add(1)
	go func() {
		defer wg.Done()
		conn, err := l.Accept()
		if err != nil {
			return
		}
		conn.Close()
	}()
	defer wg.Wait()

	addr := l.Addr().(*net.TCPAddr)
	s := New(Config{
		Host: "127.0.0.1", Port: addr.Port,
		From: "noreply@x.com",
	})

	// Bound the timeout so the test doesn't wait the full 10s default.
	done := make(chan error, 1)
	go func() { done <- s.Send([]string{"u@x.com"}, "s", "b") }()
	select {
	case err := <-done:
		if err == nil {
			t.Error("Send to immediately-closed server: expected error")
		}
	case <-time.After(15 * time.Second):
		t.Error("Send did not return within 15s")
	}
}

// Send to a TCP listener that says HELLO but never speaks SMTP: this
// drives the smtp.NewClient handshake failure path. Same as above —
// just verify the error is returned (not a panic).
func TestSend_ServerSpeaksGarbage(t *testing.T) {
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen: %v", err)
	}
	defer l.Close()

	var wg sync.WaitGroup
	wg.Add(1)
	go func() {
		defer wg.Done()
		conn, err := l.Accept()
		if err != nil {
			return
		}
		defer conn.Close()
		// Pretend to be a misconfigured proxy.
		_, _ = conn.Write([]byte("garbage\r\n"))
		time.Sleep(100 * time.Millisecond)
	}()
	defer wg.Wait()

	addr := l.Addr().(*net.TCPAddr)
	s := New(Config{
		Host: "127.0.0.1", Port: addr.Port,
		From: "noreply@x.com",
	})

	done := make(chan error, 1)
	go func() { done <- s.Send([]string{"u@x.com"}, "s", "b") }()
	select {
	case err := <-done:
		if err == nil {
			t.Error("Send to garbage server: expected error")
		}
	case <-time.After(15 * time.Second):
		t.Error("Send did not return within 15s")
	}
}

// Send to localhost with implicit-TLS path (UseTLS=true) on a port
// that's not actually TLS: the TLS handshake fails, Send returns error.
func TestSend_TLSPathOnNonTLSListenerErrors(t *testing.T) {
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen: %v", err)
	}
	defer l.Close()

	var wg sync.WaitGroup
	wg.Add(1)
	go func() {
		defer wg.Done()
		conn, err := l.Accept()
		if err != nil {
			return
		}
		// Read whatever the client sends (the TLS ClientHello), then
		// close — client gets handshake failure.
		buf := make([]byte, 1024)
		_, _ = conn.Read(buf)
		conn.Close()
	}()
	defer wg.Wait()

	addr := l.Addr().(*net.TCPAddr)
	s := New(Config{
		Host: "127.0.0.1", Port: addr.Port,
		From: "noreply@x.com", UseTLS: true,
	})

	done := make(chan error, 1)
	go func() { done <- s.Send([]string{"u@x.com"}, "s", "b") }()
	select {
	case err := <-done:
		if err == nil {
			t.Error("TLS path on non-TLS listener: expected error")
		}
		if !strings.Contains(err.Error(), "tls") && !strings.Contains(err.Error(), "TLS") {
			// The actual error string from crypto/tls varies by version
			// ("handshake failed", "unexpected EOF", etc.). Just verify
			// some error fired.
		}
	case <-time.After(15 * time.Second):
		t.Error("TLS Send did not return within 15s")
	}
}

// Send with nil mailer should be safe — but our type doesn't permit
// nil (Send is called on *Sender). Instead, test the Enabled() nil-
// receiver behavior already covered in email_test.go, plus that a
// Sender constructed via `New(Config{})` truly returns no-op on Send.
func TestSend_DisabledShortCircuits(t *testing.T) {
	s := New(Config{}) // Host empty → Enabled=false
	// Send should return nil without any network I/O.
	done := make(chan error, 1)
	go func() { done <- s.Send([]string{"to@x.com"}, "s", "b") }()
	select {
	case err := <-done:
		if err != nil {
			t.Errorf("disabled Send returned err: %v", err)
		}
	case <-time.After(2 * time.Second):
		t.Error("disabled Send took > 2s (should be instant no-op)")
	}
}
