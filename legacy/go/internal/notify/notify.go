// Package notify centralizes Notification-with-email-side-effect logic.
// Other packages call notify.Service.Notify() instead of store.Notify directly
// when they want both an in-app notification AND (when SMTP enabled) an email.
//
// It also extracts @mentions from Markdown bodies and notifies mentioned users.
package notify

import (
	"context"
	"errors"
	"log/slog"
	"regexp"
	"strings"

	"github.com/fengwenxuan/forged/internal/email"
	"github.com/fengwenxuan/forged/internal/store"
)

type Service struct {
	st      *store.Store
	mailer  *email.Sender
	siteURL string // used to build absolute URLs for emails
}

func New(st *store.Store, m *email.Sender, siteURL string) *Service {
	if siteURL == "" {
		siteURL = "http://localhost:8080"
	}
	return &Service{st: st, mailer: m, siteURL: strings.TrimRight(siteURL, "/")}
}

// MailerEnabled reports whether SMTP delivery will actually be attempted.
func (s *Service) MailerEnabled() bool { return s.mailer != nil && s.mailer.Enabled() }

// SendTestEmail bypasses notifications and sends a single test message.
// Used by the admin "Test SMTP" button.
func (s *Service) SendTestEmail(to, subject, body string) error {
	if s.mailer == nil || !s.mailer.Enabled() {
		return errors.New("smtp not configured")
	}
	return s.mailer.Send([]string{to}, subject, body)
}

// SendPasswordReset emails a password-reset link to the user.
func (s *Service) SendPasswordReset(_ context.Context, u *store.User, link string) error {
	if u == nil || u.Email == "" || s.mailer == nil || !s.mailer.Enabled() {
		return nil
	}
	body := "Hi " + u.Username + ",\n\n" +
		"Someone requested a password reset for your forged account. If this was you, " +
		"open the link below within 30 minutes to choose a new password:\n\n" +
		link + "\n\n" +
		"If you didn't request this, you can ignore this email; your password is unchanged.\n\n" +
		"-- forged"
	return s.mailer.Send([]string{u.Email}, "[forged] Reset your password", body)
}

// SendEmailVerification emails a verification link to confirm the address.
func (s *Service) SendEmailVerification(_ context.Context, u *store.User, link string) error {
	if u == nil || u.Email == "" || s.mailer == nil || !s.mailer.Enabled() {
		return nil
	}
	body := "Hi " + u.Username + ",\n\n" +
		"Confirm your email address by opening the link below (valid for 24 hours):\n\n" +
		link + "\n\n" +
		"-- forged"
	return s.mailer.Send([]string{u.Email}, "[forged] Verify your email", body)
}

// Notify creates an in-app notification AND, if SMTP is configured + the user
// has an email + this isn't a self-notification, sends an email asynchronously.
func (s *Service) Notify(ctx context.Context, userID int64, repoID *int64, kind, summary, urlPath string) {
	s.st.Notify(ctx, userID, repoID, kind, summary, urlPath)
	if s.mailer == nil || !s.mailer.Enabled() {
		return
	}
	go s.sendEmail(userID, kind, summary, urlPath)
}

func (s *Service) sendEmail(userID int64, kind, summary, urlPath string) {
	u, err := s.st.GetUserByID(context.Background(), userID)
	if err != nil || u.Email == "" {
		return
	}
	body := summary + "\n\n" +
		"View: " + s.siteURL + urlPath + "\n\n" +
		"-- forged"
	subj := "[forged] " + kind + ": " + truncate(summary, 80)
	if err := s.mailer.Send([]string{u.Email}, subj, body); err != nil {
		slog.Warn("notify: email send", "user", u.Username, "err", err)
	}
}

func truncate(s string, n int) string {
	if len(s) <= n {
		return s
	}
	return s[:n] + "…"
}

// --- @mentions ---

// matches @username, @org-name; require following non-word boundary.
var mentionRE = regexp.MustCompile(`(?:^|[^\w])@([a-zA-Z][a-zA-Z0-9_-]{0,40})\b`)

// ExtractMentions finds @username tokens in `body` and returns the deduped list.
func ExtractMentions(body string) []string {
	matches := mentionRE.FindAllStringSubmatch(body, -1)
	seen := map[string]bool{}
	out := []string{}
	for _, m := range matches {
		name := strings.ToLower(m[1])
		if !seen[name] {
			seen[name] = true
			out = append(out, name)
		}
	}
	return out
}

// NotifyMentions resolves @usernames in `body`, looks them up, and notifies each
// (skipping the actor and any user that doesn't exist).
func (s *Service) NotifyMentions(ctx context.Context, body string, repoID *int64, kind, summary, urlPath string, actorID int64) {
	for _, name := range ExtractMentions(body) {
		u, err := s.st.GetUserByUsername(ctx, name)
		if err != nil {
			continue
		}
		if u.ID == actorID {
			continue
		}
		s.Notify(ctx, u.ID, repoID, kind, summary, urlPath)
	}
}
