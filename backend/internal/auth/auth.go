// Package auth handles login, sessions, and HTTP middleware.
package auth

import (
	"context"
	"errors"
	"net/http"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/ldap"
	"github.com/fengwenxuan/forged/internal/store"
)

const (
	CookieName = "forged_session"
)

var ErrInvalidCredentials = errors.New("invalid credentials")
var ErrTOTPRequired = errors.New("two-factor authentication required")
var ErrTOTPInvalid = errors.New("invalid 2FA code")

// ErrAccountDisabled is returned by the SSO login paths when the external
// identity (or its email) belongs to a soft-deleted account.
var ErrAccountDisabled = errors.New("this account has been disabled; contact an administrator")

type ctxKey int

const userCtxKey ctxKey = 1

type Service struct {
	st   *store.Store
	ldap ldap.Config // zero value disables LDAP (Authenticate refuses)
}

func New(st *store.Store) *Service { return &Service{st: st} }

// SetLDAP attaches an LDAP config used as a password fallback during Login.
func (s *Service) SetLDAP(cfg ldap.Config) { s.ldap = cfg }
func (s *Service) LDAPEnabled() bool       { return s.ldap.Enabled() }

// Login verifies username + password.
// Order:
//  1. Existing local user with matching password → success.
//  2. Existing local user with wrong password but LDAP enabled → try LDAP bind.
//  3. Unknown username + LDAP enabled → try LDAP bind, auto-provision on success.
//
// If the user has 2FA enabled it returns ErrTOTPRequired with a non-empty
// stagingToken; the caller should respond with {totp_required: true,
// totp_token: stagingToken} and prompt for the second factor.
func (s *Service) Login(ctx context.Context, username, password, ip, userAgent string) (sess *store.Session, u *store.User, stagingToken string, err error) {
	u, _ = s.st.GetUserByUsername(ctx, username)
	if u != nil && u.Deleted {
		// Trashed accounts can't sign in — not with the local password and
		// not via the LDAP fallback below either.
		return nil, nil, "", ErrInvalidCredentials
	}
	if u != nil && store.VerifyPassword(password, u.PasswordHash) {
		// Local password OK.
	} else if s.LDAPEnabled() {
		// Fall back to LDAP. On success, link the bound DN as identity.
		ldapUser, ldapErr := ldap.Authenticate(s.ldap, username, password)
		if ldapErr != nil {
			return nil, nil, "", ErrInvalidCredentials
		}
		if u == nil {
			// Auto-provision.
			uid, _, err := s.st.CreateExternalUser(ctx, ldapUser.Username, ldapUser.Email, "ldap")
			if err != nil {
				return nil, nil, "", err
			}
			u, err = s.st.GetActiveUserByID(ctx, uid)
			if err != nil {
				return nil, nil, "", ErrInvalidCredentials
			}
		}
		_ = s.st.LinkIdentity(ctx, u.ID, "ldap", ldapUser.DN, ldapUser.Email)
	} else {
		return nil, nil, "", ErrInvalidCredentials
	}

	if _, enabled, _ := s.st.GetTOTP(ctx, u.ID); enabled {
		stagingToken = totpStaging.stage(u.ID, ip, userAgent)
		return nil, u, stagingToken, ErrTOTPRequired
	}
	sess, err = s.st.CreateSession(ctx, u.ID, ip, userAgent)
	if err != nil {
		return nil, nil, "", err
	}
	_ = s.st.RecordUserLogin(ctx, u.ID)
	return sess, u, "", nil
}

// ErrExternalEmailInUse is returned when an external identity whose email the
// IdP has NOT verified claims an email that already belongs to a local
// account. Auto-linking in that case would let anyone who can register an
// unverified address at the IdP take over the matching forged account.
var ErrExternalEmailInUse = errors.New("an account with this email already exists, " +
	"but the identity provider did not verify the email address; " +
	"sign in with your existing credentials and link this provider from account settings, " +
	"or contact an administrator")

// LoginExternal completes a login for an identity whose email is trusted
// (SAML: the IdP is configured by an admin, so its asserted email is taken as
// authoritative). If the (provider, sub) is already linked, returns that
// user. Otherwise if email matches an existing user, links + logs in.
// Otherwise auto-provisions.
func (s *Service) LoginExternal(ctx context.Context, provider, sub, email, preferredUsername, ip, userAgent string) (*store.Session, *store.User, error) {
	return s.loginExternal(ctx, provider, sub, email, true, preferredUsername, ip, userAgent)
}

// LoginExternalOIDC is LoginExternal for OIDC, where email_verified is
// reported per-login by the provider. An existing local account is
// auto-linked by email only when emailVerified is true. Otherwise a new
// account is provisioned if the email is free, and the login is refused with
// ErrExternalEmailInUse if it is taken.
func (s *Service) LoginExternalOIDC(ctx context.Context, provider, sub, email string, emailVerified bool, preferredUsername, ip, userAgent string) (*store.Session, *store.User, error) {
	return s.loginExternal(ctx, provider, sub, email, emailVerified, preferredUsername, ip, userAgent)
}

func (s *Service) loginExternal(ctx context.Context, provider, sub, email string, linkByEmail bool, preferredUsername, ip, userAgent string) (*store.Session, *store.User, error) {
	u, err := s.st.FindUserByIdentity(ctx, provider, sub)
	if err == nil {
		// Already linked.
	} else if s.st.IdentityOwnerDeleted(ctx, provider, sub) {
		// Linked to a trashed account: refuse rather than fall through to
		// email-linking / auto-provisioning a fresh account.
		return nil, nil, ErrAccountDisabled
	} else {
		// Try by email (so an existing local user gets linked, not duplicated).
		// The users.email column is COLLATE NOCASE, so this match is
		// case-insensitive.
		if email != "" {
			if existing, err2 := s.st.GetUserByEmail(ctx, email); err2 == nil {
				if existing.Deleted {
					// Never link to (and thereby revive) a trashed account,
					// and don't silently mint a duplicate for its email.
					return nil, nil, ErrAccountDisabled
				}
				if !linkByEmail {
					return nil, nil, ErrExternalEmailInUse
				}
				u = existing
				_ = s.st.LinkIdentity(ctx, u.ID, provider, sub, email)
			}
		}
		if u == nil {
			uid, _, perr := s.st.CreateExternalUser(ctx, preferredUsername, email, provider)
			if perr != nil {
				return nil, nil, perr
			}
			u, err = s.st.GetActiveUserByID(ctx, uid)
			if err != nil {
				return nil, nil, ErrAccountDisabled
			}
			_ = s.st.LinkIdentity(ctx, u.ID, provider, sub, email)
		}
	}
	sess, err := s.st.CreateSession(ctx, u.ID, ip, userAgent)
	if err != nil {
		return nil, nil, err
	}
	_ = s.st.RecordUserLogin(ctx, u.ID)
	return sess, u, nil
}

// CompleteTOTPLogin redeems a staging token + a 6-digit TOTP code OR a
// recovery code. Returns a session on success.
func (s *Service) CompleteTOTPLogin(ctx context.Context, stagingToken, code string) (*store.Session, *store.User, error) {
	pending, ok := totpStaging.consume(stagingToken)
	if !ok {
		return nil, nil, ErrTOTPInvalid
	}
	u, err := s.st.GetActiveUserByID(ctx, pending.userID)
	if err != nil {
		return nil, nil, ErrInvalidCredentials
	}
	secret, enabled, _ := s.st.GetTOTP(ctx, u.ID)
	if !enabled {
		// 2FA was disabled between step 1 and step 2 — degrade to plain login.
	}
	codeOK := false
	if VerifyCode(secret, code, time.Now()) {
		codeOK = true
	} else if s.st.ConsumeTOTPRecoveryCode(ctx, u.ID, code) {
		codeOK = true
	}
	if !codeOK {
		// Re-stage so the user can retry without re-entering password.
		newStaging := totpStaging.stage(pending.userID, pending.ip, pending.userAgent)
		return nil, nil, &totpRetryError{Staging: newStaging}
	}
	sess, err := s.st.CreateSession(ctx, u.ID, pending.ip, pending.userAgent)
	if err != nil {
		return nil, nil, err
	}
	_ = s.st.RecordUserLogin(ctx, u.ID)
	return sess, u, nil
}

// totpRetryError carries a fresh staging token so the UI can let the user
// try again without re-entering password.
type totpRetryError struct {
	Staging string
}

func (e *totpRetryError) Error() string       { return "invalid code, please try again" }
func (e *totpRetryError) IsTOTPRetry() string { return e.Staging }

// IsTOTPRetry returns the new staging token if err is a re-tryable TOTP
// failure, or "" otherwise.
func IsTOTPRetry(err error) string {
	if e, ok := err.(*totpRetryError); ok {
		return e.Staging
	}
	return ""
}

// SessionToken returns the session token from the request cookie, or "".
func SessionToken(r *http.Request) string {
	c, err := r.Cookie(CookieName)
	if err != nil {
		return ""
	}
	return c.Value
}

// VerifyBasic checks a username/password pair (used for git-over-HTTP Basic auth).
// Accepts either the user's password OR a personal access token in place of password.
// Username is ignored when a PAT is supplied (the token is self-identifying).
func (s *Service) VerifyBasic(ctx context.Context, username, password string) (*store.User, error) {
	// Try PAT first (cheaper than argon2).
	if u, err := s.st.FindUserByToken(ctx, password); err == nil {
		return u, nil
	}
	u, err := s.st.GetUserByUsername(ctx, username)
	if err != nil || u.Deleted {
		return nil, ErrInvalidCredentials
	}
	if !store.VerifyPassword(password, u.PasswordHash) {
		return nil, ErrInvalidCredentials
	}
	return u, nil
}

func (s *Service) Logout(ctx context.Context, token string) error {
	return s.st.DeleteSession(ctx, token)
}

// SetCookie writes the session cookie on the response. The Secure flag is set
// when the request arrived over TLS — either directly (r.TLS != nil) or via a
// reverse proxy that set X-Forwarded-Proto: https. This matters because a
// session cookie sent over plain HTTP can be sniffed; behind nginx/Caddy
// terminating TLS, X-Forwarded-Proto is the only signal we have.
func SetCookie(w http.ResponseWriter, r *http.Request, token string, expires time.Time) {
	http.SetCookie(w, &http.Cookie{
		Name:     CookieName,
		Value:    token,
		Path:     "/",
		Expires:  expires,
		HttpOnly: true,
		Secure:   IsHTTPSRequest(r),
		SameSite: http.SameSiteLaxMode,
	})
}

// ClearCookie expires the session cookie. Mirrors SetCookie's Secure semantics.
func ClearCookie(w http.ResponseWriter, r *http.Request) {
	http.SetCookie(w, &http.Cookie{
		Name:     CookieName,
		Value:    "",
		Path:     "/",
		MaxAge:   -1,
		HttpOnly: true,
		Secure:   IsHTTPSRequest(r),
		SameSite: http.SameSiteLaxMode,
	})
}

// IsHTTPSRequest detects whether the user-facing connection is TLS, accounting
// for a reverse proxy that terminates TLS upstream and forwards via X-Forwarded-Proto.
// Exported so callers outside this package (csrf cookie, future cookie helpers)
// share one canonical "is this connection secure?" rule.
func IsHTTPSRequest(r *http.Request) bool {
	if r == nil {
		return false
	}
	if r.TLS != nil {
		return true
	}
	if v := r.Header.Get("X-Forwarded-Proto"); v != "" {
		// May be "https, http" if there are multiple proxies — take the first.
		if i := strings.Index(v, ","); i >= 0 {
			v = strings.TrimSpace(v[:i])
		}
		return v == "https"
	}
	return false
}

// LoadUser middleware: attaches user to context if either:
//   - a valid session cookie is present (browser flow), OR
//   - a valid `Authorization: Bearer <PAT>` header is present (CLI/API flow).
//
// Anonymous OK.
func (s *Service) LoadUser(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		// 1. Bearer PAT path (works for any JSON API consumer).
		if authz := r.Header.Get("Authorization"); strings.HasPrefix(authz, "Bearer ") {
			token := strings.TrimPrefix(authz, "Bearer ")
			if u, err := s.st.FindUserByToken(r.Context(), token); err == nil && u != nil {
				ctx := context.WithValue(r.Context(), userCtxKey, u)
				next.ServeHTTP(w, r.WithContext(ctx))
				return
			}
		}
		// 2. Session cookie path (browser).
		c, err := r.Cookie(CookieName)
		if err != nil || c.Value == "" {
			next.ServeHTTP(w, r)
			return
		}
		sess, err := s.st.GetSession(r.Context(), c.Value)
		if err != nil {
			next.ServeHTTP(w, r)
			return
		}
		if time.Since(sess.LastSeenAt) > 5*time.Minute {
			s.st.TouchSession(r.Context(), c.Value)
		}
		u, err := s.st.GetActiveUserByID(r.Context(), sess.UserID)
		if err != nil {
			next.ServeHTTP(w, r)
			return
		}
		ctx := context.WithValue(r.Context(), userCtxKey, u)
		next.ServeHTTP(w, r.WithContext(ctx))
	})
}

// RequireUser middleware: 401 with JSON body if no user.
func RequireUser(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if FromContext(r.Context()) == nil {
			w.Header().Set("Content-Type", "application/json")
			w.WriteHeader(http.StatusUnauthorized)
			_, _ = w.Write([]byte(`{"error":"unauthorized"}`))
			return
		}
		next.ServeHTTP(w, r)
	})
}

func FromContext(ctx context.Context) *store.User {
	u, _ := ctx.Value(userCtxKey).(*store.User)
	return u
}

func WithUser(ctx context.Context, u *store.User) context.Context {
	return context.WithValue(ctx, userCtxKey, u)
}
