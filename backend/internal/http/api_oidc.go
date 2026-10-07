package http

import (
	"context"
	"errors"
	"log/slog"
	"net/http"
	"net/url"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/oidc"
	"github.com/fengwenxuan/forged/internal/samlauth"
)

// OIDC flow:
//   GET  /api/auth/oidc/{name}/start    → 302 to provider authorize URL
//   GET  /api/auth/oidc/{name}/callback → exchange code, login or provision

const oidcStateCookie = "forged_oidc_state"
const oidcReturnCookie = "forged_oidc_return"

func (h *Handler) oidcRedirectURI(r *http.Request, name string) string {
	scheme := "http"
	if r.TLS != nil || r.Header.Get("X-Forwarded-Proto") == "https" {
		scheme = "https"
	}
	host := r.Host
	if fh := r.Header.Get("X-Forwarded-Host"); fh != "" {
		host = fh
	}
	return scheme + "://" + host + "/api/auth/oidc/" + name + "/callback"
}

// /api/auth/oidc/providers — public list for the login page's SSO button.
func (h *Handler) handleOIDCProviders(w http.ResponseWriter, r *http.Request) {
	if h.OIDC == nil {
		httpx.WriteJSON(w, http.StatusOK, []oidc.ProviderInfo{})
		return
	}
	httpx.WriteJSON(w, http.StatusOK, h.OIDC.List())
}

func (h *Handler) handleOIDCStart(w http.ResponseWriter, r *http.Request) {
	if h.OIDC == nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "no OIDC providers configured")
		return
	}
	name := chi.URLParam(r, "name")
	prov, ok := h.OIDC.Get(name)
	if !ok {
		httpx.WriteError(w, http.StatusNotFound, "unknown provider: "+name)
		return
	}
	// State (CSRF), nonce (ID token replay) and PKCE verifier live in one
	// short-lived HttpOnly cookie scoped to this provider's callback.
	ar := oidc.NewAuthRequest()
	http.SetCookie(w, &http.Cookie{
		Name:     oidcStateCookie,
		Value:    ar.Encode(),
		Path:     "/api/auth/oidc/" + name,
		HttpOnly: true,
		SameSite: http.SameSiteLaxMode,
		Secure:   r.TLS != nil,
		MaxAge:   300, // 5 min
	})
	if rt := strings.TrimSpace(r.URL.Query().Get("return")); rt != "" && samlauth.SafeReturnPath(rt) == rt {
		http.SetCookie(w, &http.Cookie{
			Name:     oidcReturnCookie,
			Value:    url.QueryEscape(rt),
			Path:     "/api/auth/oidc/" + name,
			HttpOnly: true,
			SameSite: http.SameSiteLaxMode,
			Secure:   r.TLS != nil,
			MaxAge:   300,
		})
	}
	http.Redirect(w, r, prov.AuthURL(h.oidcRedirectURI(r, name), ar), http.StatusFound)
}

func (h *Handler) handleOIDCCallback(w http.ResponseWriter, r *http.Request) {
	if h.OIDC == nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "no OIDC providers configured")
		return
	}
	name := chi.URLParam(r, "name")
	prov, ok := h.OIDC.Get(name)
	if !ok {
		httpx.WriteError(w, http.StatusNotFound, "unknown provider")
		return
	}
	q := r.URL.Query()
	if errMsg := q.Get("error"); errMsg != "" {
		httpx.WriteError(w, http.StatusBadRequest, "provider returned error: "+errMsg+" "+q.Get("error_description"))
		return
	}
	code := q.Get("code")
	state := q.Get("state")
	if code == "" || state == "" {
		httpx.WriteError(w, http.StatusBadRequest, "missing code or state")
		return
	}
	cookie, err := r.Cookie(oidcStateCookie)
	var ar oidc.AuthRequest
	if err == nil {
		ar, ok = oidc.DecodeAuthRequest(cookie.Value)
	}
	if err != nil || !ok || !ar.StateMatches(state) {
		httpx.WriteError(w, http.StatusForbidden, "state mismatch (possible CSRF or expired flow)")
		return
	}
	// Clear the state cookie: the flow is single-use.
	http.SetCookie(w, &http.Cookie{Name: oidcStateCookie, Value: "", Path: "/api/auth/oidc/" + name, MaxAge: -1})

	ctx, cancel := context.WithTimeout(r.Context(), 15*time.Second)
	defer cancel()
	ui, err := prov.Exchange(ctx, code, h.oidcRedirectURI(r, name), ar)
	if err != nil {
		slog.Warn("oidc: login rejected", "provider", name, "ip", httpx.ClientIP(r), "err", err)
		httpx.WriteError(w, http.StatusBadGateway, "token exchange: "+err.Error())
		return
	}

	provKey := "oidc:" + name
	username := ui.PreferredUsername
	if username == "" && ui.Email != "" {
		if at := strings.IndexByte(ui.Email, '@'); at > 0 {
			username = ui.Email[:at]
		}
	}
	// Auto-link to an existing local account by email only if the provider
	// vouches for the address (email_verified=true); see LoginExternalOIDC.
	sess, u, err := h.Auth.LoginExternalOIDC(r.Context(), provKey, ui.Sub, ui.Email, ui.EmailVerified,
		username, httpx.ClientIP(r), r.UserAgent())
	if errors.Is(err, auth.ErrExternalEmailInUse) {
		slog.Warn("oidc: refused unverified-email link", "provider", name, "ip", httpx.ClientIP(r))
		httpx.WriteError(w, http.StatusConflict, err.Error())
		return
	}
	if errors.Is(err, auth.ErrAccountDisabled) {
		slog.Warn("oidc: refused login for disabled account", "provider", name, "ip", httpx.ClientIP(r))
		httpx.WriteError(w, http.StatusForbidden, err.Error())
		return
	}
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Store.RecordLogin(r.Context(), u.ID, httpx.ClientIP(r), r.UserAgent(), "oidc", true, "")
	auth.SetCookie(w, r, sess.Token, sess.ExpiresAt)
	// Bounce to /repos by default; honor return cookie if present.
	dest := samlauth.DefaultReturnPath
	if rc, err := r.Cookie(oidcReturnCookie); err == nil {
		if v, err := url.QueryUnescape(rc.Value); err == nil {
			dest = samlauth.SafeReturnPath(v)
		}
		http.SetCookie(w, &http.Cookie{Name: oidcReturnCookie, Value: "", Path: "/api/auth/oidc/" + name, MaxAge: -1})
	}
	http.Redirect(w, r, dest, http.StatusFound)
}
