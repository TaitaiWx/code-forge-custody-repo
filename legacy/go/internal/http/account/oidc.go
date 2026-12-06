package account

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
	"github.com/fengwenxuan/forged/internal/store"
)

// OIDC flow:
//   GET  /api/auth/oidc/{name}/start    → 302 to provider authorize URL
//   GET  /api/auth/oidc/{name}/callback → exchange code, login or provision

const oidcStateCookie = "forged_oidc_state"
const oidcReturnCookie = "forged_oidc_return"

func (h *Handler) oidcRedirectURI(r *http.Request, name string) string {
	return h.PublicBaseURL(r) + "/api/auth/oidc/" + name + "/callback"
}

// /api/auth/oidc/providers — public list for the login page's SSO button.
func (h *Handler) OIDCProviders(w http.ResponseWriter, r *http.Request) {
	h.WritePublicSSOProviders(w, r, "oidc")
}

func (h *Handler) OIDCStart(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Cache-Control", "no-store")
	name := chi.URLParam(r, "name")
	prov, err := h.ResolveSSO(r.Context(), "oidc", name)
	if err != nil {
		httpx.WriteSSOError(w, err)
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
		Secure:   auth.IsHTTPSRequest(r),
		MaxAge:   300, // 5 min
	})
	if rt := strings.TrimSpace(r.URL.Query().Get("return")); rt != "" && samlauth.SafeReturnPath(rt) == rt {
		http.SetCookie(w, &http.Cookie{
			Name:     oidcReturnCookie,
			Value:    url.QueryEscape(rt),
			Path:     "/api/auth/oidc/" + name,
			HttpOnly: true,
			SameSite: http.SameSiteLaxMode,
			Secure:   auth.IsHTTPSRequest(r),
			MaxAge:   300,
		})
	}
	http.Redirect(w, r, prov.OIDC.AuthURL(h.oidcRedirectURI(r, name), ar), http.StatusFound)
}

func (h *Handler) OIDCCallback(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Cache-Control", "no-store")
	name := chi.URLParam(r, "name")
	prov, err := h.ResolveSSO(r.Context(), "oidc", name)
	if err != nil {
		httpx.WriteSSOError(w, err)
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
	if token, linking := strings.CutPrefix(state, oidcLinkStatePrefix); linking {
		h.oidcLinkCallback(w, r, name, token, code, prov)
		return
	}
	cookie, err := r.Cookie(oidcStateCookie)
	var ar oidc.AuthRequest
	var ok bool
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
	ui, err := prov.OIDC.Exchange(ctx, code, h.oidcRedirectURI(r, name), ar)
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
	sess, u, err := h.Auth.LoginSSO(r.Context(), store.SSOIdentityClaim{
		Provider: provKey, Issuer: prov.OIDC.Discover.Issuer, Subject: ui.Sub, Email: ui.Email, PreferredUsername: username,
	}, httpx.ClientIP(r), r.UserAgent(), prov.Version)
	if errors.Is(err, store.ErrSSOProviderChanged) {
		httpx.WriteSSOError(w, err)
		return
	}
	if err != nil {
		writeIdentityError(w, err)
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

func (h *Handler) oidcLinkCallback(w http.ResponseWriter, r *http.Request, name, token, code string, provider *httpx.SSOProvider) {
	pending, err := h.consumeIdentityLink(r, "oidc", name, token, provider)
	if err != nil {
		writeIdentityError(w, err)
		return
	}
	pending.OIDCRequest.State = oidcLinkStatePrefix + token
	ctx, cancel := context.WithTimeout(r.Context(), 15*time.Second)
	defer cancel()
	identity, err := provider.OIDC.Exchange(ctx, code, h.oidcRedirectURI(r, name), pending.OIDCRequest)
	if err != nil {
		slog.Warn("oidc: identity link rejected", "provider", name, "err", err)
		httpx.WriteError(w, http.StatusBadGateway, "external verification failed")
		return
	}
	h.approveIdentityLink(w, r, pending, identity.Sub, identity.Email)
}
