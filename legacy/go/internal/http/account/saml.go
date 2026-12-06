package account

import (
	"errors"
	"log/slog"
	"net/http"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/samlauth"
	"github.com/fengwenxuan/forged/internal/store"
)

// =============================================================================
// SAML 2.0 SP endpoints. Mirror the OIDC handlers in oidc.go.
//
//   GET  /api/auth/saml/providers       — public list for the login page
//   GET  /api/auth/saml/{name}/metadata — SP metadata XML for the IdP to import
//   GET  /api/auth/saml/{name}/start    — 302 to IdP login (AuthnRequest)
//   POST /api/auth/saml/{name}/acs      — IdP posts SAMLResponse here
// =============================================================================

func (h *Handler) SAMLProviders(w http.ResponseWriter, r *http.Request) {
	h.WritePublicSSOProviders(w, r, "saml")
}

func (h *Handler) SAMLMetadata(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Cache-Control", "no-store")
	name := chi.URLParam(r, "name")
	prov, err := h.ResolveSSO(r.Context(), "saml", name)
	if err != nil {
		httpx.WriteSSOError(w, err)
		return
	}
	xml, err := prov.SAML.MetadataXML()
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.Header().Set("Content-Type", "application/samlmetadata+xml")
	w.Write(xml)
}

func (h *Handler) SAMLStart(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Cache-Control", "no-store")
	name := chi.URLParam(r, "name")
	prov, err := h.ResolveSSO(r.Context(), "saml", name)
	if err != nil {
		httpx.WriteSSOError(w, err)
		return
	}
	if err := prov.SAML.StartLogin(w, r, r.URL.Query().Get("return_to")); err != nil {
		slog.Warn("saml: login initiation failed", "provider", name, "err", err)
		httpx.WriteError(w, http.StatusInternalServerError, "saml: could not start authentication")
		return
	}
}

func (h *Handler) SAMLACS(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Cache-Control", "no-store")
	name := chi.URLParam(r, "name")
	prov, err := h.ResolveSSO(r.Context(), "saml", name)
	if err != nil {
		httpx.WriteSSOError(w, err)
		return
	}
	id, err := prov.SAML.AssertionConsumer(r)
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
	if id.LinkToken != "" {
		pending, err := h.consumeIdentityLink(r, "saml", name, id.LinkToken, prov)
		if err != nil {
			writeIdentityError(w, err)
			return
		}
		h.approveIdentityLink(w, r, pending, id.NameID, id.Email)
		return
	}
	sess, u, err := h.Auth.LoginSSO(r.Context(), store.SSOIdentityClaim{
		Provider: "saml:" + name, Issuer: prov.SAML.Issuer(), Subject: id.NameID, Email: id.Email,
		PreferredUsername: preferredUsernameFromSAML(id),
	}, httpx.ClientIP(r), r.UserAgent(), prov.Version)
	if errors.Is(err, store.ErrSSOProviderChanged) {
		httpx.WriteSSOError(w, err)
		return
	}
	if err != nil {
		writeIdentityError(w, err)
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
