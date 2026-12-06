// Package email is a tiny SMTP sender. Optional — if SMTPHost is empty, all
// Send calls are no-ops (logged at info). No deps beyond stdlib.
package email

import (
	"crypto/tls"
	"errors"
	"fmt"
	"log/slog"
	"net"
	"net/smtp"
	"strconv"
	"strings"
	"time"
)

type Config struct {
	Host     string // e.g. smtp.gmail.com
	Port     int    // 587 (STARTTLS) or 465 (TLS)
	Username string
	Password string
	From     string // e.g. "forged <noreply@example.com>"
	UseTLS   bool   // true for implicit TLS (port 465); false for STARTTLS
}

type Sender struct {
	cfg Config
}

func New(cfg Config) *Sender { return &Sender{cfg: cfg} }

func (s *Sender) Enabled() bool { return s != nil && s.cfg.Host != "" && s.cfg.From != "" }

// Send delivers a plain-text email. Returns nil immediately if disabled.
func (s *Sender) Send(to []string, subject, body string) error {
	if !s.Enabled() {
		slog.Debug("email: skipped (disabled)", "to", to, "subject", subject)
		return nil
	}
	if len(to) == 0 {
		return errors.New("no recipients")
	}
	addr := net.JoinHostPort(s.cfg.Host, strconv.Itoa(s.cfg.Port))
	auth := smtp.PlainAuth("", s.cfg.Username, s.cfg.Password, s.cfg.Host)

	msg := buildMessage(s.cfg.From, to, subject, body)

	if s.cfg.UseTLS {
		conn, err := tls.Dial("tcp", addr, &tls.Config{ServerName: s.cfg.Host, MinVersion: tls.VersionTLS12})
		if err != nil {
			return fmt.Errorf("tls dial: %w", err)
		}
		defer conn.Close()
		c, err := smtp.NewClient(conn, s.cfg.Host)
		if err != nil {
			return err
		}
		defer c.Quit()
		return sendViaClient(c, auth, s.cfg.From, to, msg)
	}
	// STARTTLS path
	conn, err := net.DialTimeout("tcp", addr, 10*time.Second)
	if err != nil {
		return fmt.Errorf("dial: %w", err)
	}
	c, err := smtp.NewClient(conn, s.cfg.Host)
	if err != nil {
		conn.Close()
		return err
	}
	defer c.Quit()
	if err := c.StartTLS(&tls.Config{ServerName: s.cfg.Host, MinVersion: tls.VersionTLS12}); err != nil {
		return fmt.Errorf("starttls: %w", err)
	}
	return sendViaClient(c, auth, s.cfg.From, to, msg)
}

func sendViaClient(c *smtp.Client, auth smtp.Auth, from string, to []string, msg []byte) error {
	if auth != nil {
		if err := c.Auth(auth); err != nil {
			return fmt.Errorf("auth: %w", err)
		}
	}
	if err := c.Mail(stripDisplayName(from)); err != nil {
		return fmt.Errorf("MAIL FROM: %w", err)
	}
	for _, rcpt := range to {
		if err := c.Rcpt(rcpt); err != nil {
			return fmt.Errorf("RCPT TO %s: %w", rcpt, err)
		}
	}
	w, err := c.Data()
	if err != nil {
		return err
	}
	if _, err := w.Write(msg); err != nil {
		return err
	}
	return w.Close()
}

func buildMessage(from string, to []string, subject, body string) []byte {
	var b strings.Builder
	b.WriteString("From: " + from + "\r\n")
	b.WriteString("To: " + strings.Join(to, ", ") + "\r\n")
	b.WriteString("Subject: " + subject + "\r\n")
	b.WriteString("MIME-Version: 1.0\r\n")
	b.WriteString("Content-Type: text/plain; charset=UTF-8\r\n")
	b.WriteString("\r\n")
	b.WriteString(body)
	return []byte(b.String())
}

// stripDisplayName turns "name <addr>" into "addr".
func stripDisplayName(s string) string {
	if lt := strings.Index(s, "<"); lt >= 0 {
		if gt := strings.Index(s[lt+1:], ">"); gt >= 0 {
			return s[lt+1 : lt+1+gt]
		}
	}
	return s
}
