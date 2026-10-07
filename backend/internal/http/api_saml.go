package http

import (
	"net/http"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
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
	if h.saml == nil {
		writeJSON(w, http.StatusOK, []samlauth.ProviderInfo{})
		return
	}
	writeJSON(w, http.StatusOK, h.saml.List())
}

func (h *Handler) handleSAMLMetadata(w http.ResponseWriter, r *http.Request) {
	if h.saml == nil {
		writeError(w, http.StatusServiceUnavailable, "no SAML providers configured")
		return
	}
	name := chi.URLParam(r, "name")
	prov, ok := h.saml.Get(name)
	if !ok {
		writeError(w, http.StatusNotFound, "unknown provider")
		return
	}
	xml, err := prov.MetadataXML()
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.Header().Set("Content-Type", "application/samlmetadata+xml")
	w.Write(xml)
}

func (h *Handler) handleSAMLStart(w http.ResponseWriter, r *http.Request) {
	if h.saml == nil {
		writeError(w, http.StatusServiceUnavailable, "no SAML providers configured")
		return
	}
	name := chi.URLParam(r, "name")
	prov, ok := h.saml.Get(name)
	if !ok {
		writeError(w, http.StatusNotFound, "unknown provider")
		return
	}
	relayState := r.URL.Query().Get("return_to")
	if relayState == "" {
		relayState = "/repos"
	}
	if err := prov.StartLogin(w, r, relayState); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
}

func (h *Handler) handleSAMLACS(w http.ResponseWriter, r *http.Request) {
	if h.saml == nil {
		writeError(w, http.StatusServiceUnavailable, "no SAML providers configured")
		return
	}
	name := chi.URLParam(r, "name")
	prov, ok := h.saml.Get(name)
	if !ok {
		writeError(w, http.StatusNotFound, "unknown provider")
		return
	}
	id, err := prov.AssertionConsumer(r)
	if err != nil {
		writeError(w, http.StatusBadRequest, "saml: "+err.Error())
		return
	}
	if id.NameID == "" {
		writeError(w, http.StatusBadRequest, "saml: missing NameID")
		return
	}
	// Map asserted identity to a forged user (creates one on first sight).
	provider := "saml:" + name
	preferred := preferredUsernameFromSAML(id)
	sess, u, err := h.auth.LoginExternal(r.Context(), provider, id.NameID, id.Email, preferred,
		clientIP(r), r.UserAgent())
	if err != nil {
		writeError(w, http.StatusInternalServerError, "saml: provision: "+err.Error())
		return
	}
	h.store.RecordLogin(r.Context(), u.ID, clientIP(r), r.UserAgent(), "saml", true, "")
	auth.SetCookie(w, r, sess.Token, sess.ExpiresAt)
	// Honor RelayState as the post-login destination.
	dest := r.PostForm.Get("RelayState")
	if dest == "" || !strings.HasPrefix(dest, "/") {
		dest = "/repos"
	}
	http.Redirect(w, r, dest, http.StatusFound)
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
