package http

import (
	"errors"
	"log/slog"
	"net/http"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/samlauth"
)

// =============================================================================
// SAML 2.0 SP endpoints. Mirror the OIDC handlers in api_oidc.go.
//
//   GET  /api/auth/saml/providers       — public list for the login page
//   GET  /api/auth/saml/{name}/metadata — SP metadata XML for the IdP to import
//   GET  /api/auth/saml/{name}/start    — 302 to IdP login (AuthnRequest)
//   POST /api/auth/saml/{name}/acs      — IdP posts SAMLResponse here
// =============================================================================

func (h *Handler) handleSAMLProviders(w http.ResponseWriter, r *http.Request) {
	if h.SAML == nil {
		httpx.WriteJSON(w, http.StatusOK, []samlauth.ProviderInfo{})
		return
	}
	httpx.WriteJSON(w, http.StatusOK, h.SAML.List())
}

func (h *Handler) handleSAMLMetadata(w http.ResponseWriter, r *http.Request) {
	if h.SAML == nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "no SAML providers configured")
		return
	}
	name := chi.URLParam(r, "name")
	prov, ok := h.SAML.Get(name)
	if !ok {
		httpx.WriteError(w, http.StatusNotFound, "unknown provider")
		return
	}
	xml, err := prov.MetadataXML()
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.Header().Set("Content-Type", "application/samlmetadata+xml")
	w.Write(xml)
}

func (h *Handler) handleSAMLStart(w http.ResponseWriter, r *http.Request) {
	if h.SAML == nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "no SAML providers configured")
		return
	}
	name := chi.URLParam(r, "name")
	prov, ok := h.SAML.Get(name)
	if !ok {
		httpx.WriteError(w, http.StatusNotFound, "unknown provider")
		return
	}
	if err := prov.StartLogin(w, r, r.URL.Query().Get("return_to")); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
}

func (h *Handler) handleSAMLACS(w http.ResponseWriter, r *http.Request) {
	if h.SAML == nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "no SAML providers configured")
		return
	}
	name := chi.URLParam(r, "name")
	prov, ok := h.SAML.Get(name)
	if !ok {
		httpx.WriteError(w, http.StatusNotFound, "unknown provider")
		return
	}
	id, err := prov.AssertionConsumer(r)
	if err != nil {
		// The detailed reason (bad signature, wrong audience, replay, ...)
		// goes to the server log for the admin; the browser gets a generic
		// message so the ACS is not a validation oracle.
		slog.Warn("saml: assertion rejected", "provider", name, "ip", httpx.ClientIP(r), "err", err)
		httpx.WriteError(w, http.StatusBadRequest, "saml: authentication failed")
		return
	}
	if id.NameID == "" {
		httpx.WriteError(w, http.StatusBadRequest, "saml: missing NameID")
		return
	}
	// Map asserted identity to a forged user (creates one on first sight).
	//
	// Account linking: unlike OIDC (which only auto-links by email when the
	// provider reports email_verified=true, see handleOIDCCallback), SAML
	// assertions are trusted to auto-link to an existing local account by
	// email. SAML IdPs are enterprise directories registered by an instance
	// admin, the assertion is signature-checked against that admin-pinned
	// certificate, and SAML has no standard email-verification attribute — so
	// the asserted email is treated as authoritative. Only configure SAML
	// providers whose email attribute users cannot self-assert.
	provider := "saml:" + name
	preferred := preferredUsernameFromSAML(id)
	sess, u, err := h.Auth.LoginExternal(r.Context(), provider, id.NameID, id.Email, preferred,
		httpx.ClientIP(r), r.UserAgent())
	if errors.Is(err, auth.ErrAccountDisabled) {
		httpx.WriteError(w, http.StatusForbidden, err.Error())
		return
	}
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "saml: provision: "+err.Error())
		return
	}
	h.Store.RecordLogin(r.Context(), u.ID, httpx.ClientIP(r), r.UserAgent(), "saml", true, "")
	auth.SetCookie(w, r, sess.Token, sess.ExpiresAt)
	// ReturnTo is the path recorded at /start (SP-initiated) or the IdP's
	// RelayState (IdP-initiated); SafeReturnPath blocks open redirects.
	http.Redirect(w, r, samlauth.SafeReturnPath(id.ReturnTo), http.StatusFound)
}

// preferredUsernameFromSAML picks a sensible local username from SAML attrs.
// Order: explicit `preferred_username` attr → email local-part → NameID.
func preferredUsernameFromSAML(id *samlauth.Identity) string {
	if v := id.Attributes["preferred_username"]; len(v) > 0 && v[0] != "" {
		return v[0]
	}
	if v := id.Attributes["uid"]; len(v) > 0 && v[0] != "" {
		return v[0]
	}
	if id.Email != "" {
		if i := strings.Index(id.Email, "@"); i > 0 {
			return id.Email[:i]
		}
	}
	if i := strings.Index(id.NameID, "@"); i > 0 {
		return id.NameID[:i]
	}
	return id.NameID
}
