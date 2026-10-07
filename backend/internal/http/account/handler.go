// Package account serves authentication and self-service account
// management: password/TOTP login, registration, OIDC and SAML SSO, email
// verification and password reset, sessions and login history, SSH/GPG
// keys, personal access tokens, saved replies and quotas.
package account

import "github.com/fengwenxuan/forged/internal/http/httpx"

// Handler serves the account and authentication endpoints.
type Handler struct {
	*httpx.Server
}

// New returns a Handler backed by the shared dependency bundle.
func New(s *httpx.Server) *Handler { return &Handler{Server: s} }
