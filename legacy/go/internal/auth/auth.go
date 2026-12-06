// Package auth handles login, sessions, and HTTP middleware.
package auth

import (
	"context"
	"errors"
	"net/http"
	"net/mail"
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

func (s *Service) LDAPIdentityIssuer() string {
	if !s.LDAPEnabled() {
		return ""
	}
	issuer, _ := s.ldap.Issuer()
	return issuer
}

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
		// LDAP proves control of a directory DN. Never assign the caller an
		// existing local account based on the submitted username or email.
		issuer, err := s.ldap.Issuer()
		if err != nil {
			return nil, nil, "", ErrInvalidCredentials
		}
		ldapUser, ldapErr := ldap.Authenticate(s.ldap, username, password)
		if ldapErr != nil {
			return nil, nil, "", ErrInvalidCredentials
		}
		email := strings.TrimSpace(ldapUser.Email)
		if addr, err := mail.ParseAddress(email); err != nil || addr.Address != email || len(email) > 254 {
			email = ""
		}
		identity, err := s.st.ResolveSSOIdentity(ctx, store.SSOIdentityClaim{
			Provider: "ldap", Issuer: issuer, Subject: ldapUser.DN, Email: email,
			PreferredUsername: ldapUser.Username,
		}, nil)
		if err != nil {
			return nil, nil, "", ErrInvalidCredentials
		}
		u, err = s.st.GetActiveUserByID(ctx, identity.UserID)
		if err != nil {
			return nil, nil, "", ErrInvalidCredentials
		}
	} else {
		return nil, nil, "", ErrInvalidCredentials
	}

	return s.completePrimaryLogin(ctx, u, ip, userAgent, 0, "")
}

// CompletePasskeyLogin runs after verification of a registered credential.
func (s *Service) CompletePasskeyLogin(ctx context.Context, u *store.User, passkeyID int64, ip, userAgent, browser string) (*store.Session, *store.User, string, error) {
	if passkeyID <= 0 || browser == "" {
		return nil, nil, "", ErrInvalidCredentials
	}
	return s.completePrimaryLogin(ctx, u, ip, userAgent, passkeyID, store.AuthChallengeKey(browser))
}

func (s *Service) completePrimaryLogin(ctx context.Context, u *store.User, ip, userAgent string, passkeyID int64, binding string) (*store.Session, *store.User, string, error) {
	_, enabled, err := s.st.GetTOTP(ctx, u.ID)
	if err != nil {
		return nil, nil, "", err
	}
	if enabled {
		staging, err := s.stageTOTP(ctx, pendingTOTPLogin{
			UserID: u.ID, IP: ip, UserAgent: userAgent, PasswordDigest: store.AuthChallengeKey(u.PasswordHash),
			Expires: time.Now().Add(TwoFactorTTL), BrowserBinding: binding, PasskeyID: passkeyID,
		})
		if err != nil {
			return nil, nil, "", err
		}
		return nil, u, staging, ErrTOTPRequired
	}
	sess, err := s.sessionAfterVerification(ctx, u, passkeyID, ip, userAgent, "")
	if err != nil {
		return nil, nil, "", err
	}
	_ = s.st.RecordUserLogin(ctx, u.ID)
	return sess, u, "", nil
}

// LoginSSO finishes an authentication with a verified issuer and subject.
func (s *Service) LoginSSO(ctx context.Context, claim store.SSOIdentityClaim, ip, userAgent string, version *store.SSOProviderVersion) (*store.Session, *store.User, error) {
	identity, err := s.st.ResolveSSOIdentity(ctx, claim, version)
	if err != nil {
		return nil, nil, err
	}
	u, err := s.st.GetActiveUserByID(ctx, identity.UserID)
	if err != nil {
		return nil, nil, err
	}
	session, err := s.st.CreateSSOIdentitySession(ctx, identity, ip, userAgent, version)
	if err != nil {
		return nil, nil, err
	}
	_ = s.st.RecordUserLogin(ctx, u.ID)
	return session, u, nil
}

// CompleteTOTPLogin redeems a staging token + a 6-digit TOTP code OR a
// recovery code. Returns a session on success.
func (s *Service) CompleteTOTPLogin(ctx context.Context, stagingToken, code string) (*store.Session, *store.User, error) {
	session, user, _, err := s.CompleteBrowserTOTPLogin(ctx, stagingToken, code, "")
	return session, user, err
}

func (s *Service) CompleteBrowserTOTPLogin(ctx context.Context, stagingToken, code, browser string) (*store.Session, *store.User, string, error) {
	pending, err := s.consumeTOTP(ctx, stagingToken, browser)
	if errors.Is(err, store.ErrNotFound) {
		return nil, nil, "", ErrTOTPInvalid
	}
	if err != nil {
		return nil, nil, "", err
	}
	u, err := s.st.GetActiveUserByID(ctx, pending.UserID)
	if err != nil || store.AuthChallengeKey(u.PasswordHash) != pending.PasswordDigest {
		return nil, nil, "", ErrInvalidCredentials
	}
	secret, enabled, err := s.st.GetTOTP(ctx, u.ID)
	if err != nil {
		return nil, nil, "", err
	}
	if !enabled {
		return nil, nil, "", ErrTOTPInvalid
	}
	method := "totp"
	if pending.PasskeyID != 0 {
		active, err := s.st.PasskeyActive(ctx, u.ID, pending.PasskeyID)
		if err != nil {
			return nil, nil, "", err
		}
		policy, err := s.st.EffectivePoliciesForUser(ctx, u.ID)
		if err != nil {
			return nil, nil, "", err
		}
		if !active || policy != nil && policy.RequireSSO {
			return nil, nil, "", ErrTOTPInvalid
		}
		method = "passkey_totp"
	}
	codeOK := false
	if VerifyCode(secret, code, time.Now()) {
		codeOK = true
	} else if s.st.ConsumeTOTPRecoveryCode(ctx, u.ID, code) {
		codeOK = true
	}
	if !codeOK {
		// Re-stage so the user can retry without re-entering password.
		newStaging, err := s.stageTOTP(ctx, pending)
		if err != nil {
			return nil, nil, "", err
		}
		return nil, nil, "", &totpRetryError{Staging: newStaging}
	}
	sess, err := s.sessionAfterVerification(ctx, u, pending.PasskeyID, pending.IP, pending.UserAgent, secret)
	if err != nil {
		return nil, nil, "", err
	}
	_ = s.st.RecordUserLogin(ctx, u.ID)
	return sess, u, method, nil
}

func (s *Service) sessionAfterVerification(ctx context.Context, user *store.User, passkeyID int64, ip, userAgent, totpSecret string) (*store.Session, error) {
	if passkeyID != 0 {
		return s.st.CreatePasskeySession(ctx, user.ID, passkeyID, ip, userAgent, totpSecret)
	}
	session, err := s.st.CreatePasswordSession(ctx, user.ID, user.PasswordHash, ip, userAgent, totpSecret)
	if errors.Is(err, store.ErrNotFound) {
		return nil, ErrInvalidCredentials
	}
	return session, err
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
	var e *totpRetryError
	if errors.As(err, &e) {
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
