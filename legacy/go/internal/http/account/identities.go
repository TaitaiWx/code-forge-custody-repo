package account

import (
	"encoding/json"
	"errors"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/oidc"
	"github.com/fengwenxuan/forged/internal/store"
)

const (
	identityLinkRequest  = "identity-link-request"
	identityLinkApproval = "identity-link-approval"
	oidcLinkStatePrefix  = "link:"
	identityLinkTTL      = 5 * time.Minute
	identityReauthTTL    = 10 * time.Minute
)

type identityLink struct {
	UserID       int64
	Binding      string
	Verification string
	Kind         string
	Name         string
	Issuer       string
	DisplayName  string
	Version      *store.SSOProviderVersion
	OIDCRequest  oidc.AuthRequest
	Claim        store.SSOIdentityClaim
}

type identityCredentials struct {
	Password string `json:"password"`
	TOTPCode string `json:"totp_code"`
}

func (h *Handler) ListIdentities(w http.ResponseWriter, r *http.Request) {
	user := auth.FromContext(r.Context())
	session := h.browserSession(w, r, user)
	if session == nil {
		return
	}
	keys, err := h.Store.ListSSOIdentities(r.Context(), user.ID)
	if err != nil {
		writeIdentityError(w, err)
		return
	}
	methods := h.availableIdentityMethods(r, keys, 0)
	currentIssuer := make(map[string]string, len(methods))
	for _, method := range methods {
		currentIssuer[method.Provider] = method.Issuer
	}
	for i := range keys {
		issuer, enabled := currentIssuer[keys[i].Provider]
		keys[i].Available = enabled && issuer == keys[i].Issuer
	}
	providers, err := h.SSOProviderList(r.Context(), "")
	if err != nil {
		writeIdentityError(w, err)
		return
	}
	_, totp, err := h.Store.GetTOTP(r.Context(), user.ID)
	if err != nil {
		writeIdentityError(w, err)
		return
	}
	w.Header().Set("Cache-Control", "no-store")
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"identities": keys, "providers": providers, "recent": time.Since(session.CreatedAt) <= identityReauthTTL, "totp_enabled": totp,
	})
}

func (h *Handler) BeginIdentityLink(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Cache-Control", "no-store")
	user := auth.FromContext(r.Context())
	session := h.browserSession(w, r, user)
	if session == nil {
		return
	}
	var input identityCredentials
	if !decodeIdentityRequest(w, r, &input) {
		return
	}
	verification, _, ok := h.identityVerification(w, r, user, session, input)
	if !ok {
		return
	}
	kind, name := chi.URLParam(r, "kind"), chi.URLParam(r, "name")
	if kind != "oidc" && kind != "saml" {
		httpx.WriteError(w, http.StatusNotFound, "unsupported identity provider type")
		return
	}
	provider, err := h.ResolveSSO(r.Context(), kind, name)
	if err != nil {
		httpx.WriteSSOError(w, err)
		return
	}
	issuer, display := identityProviderInfo(provider)
	if issuer == "" {
		httpx.WriteError(w, http.StatusServiceUnavailable, "identity provider has no issuer")
		return
	}
	pending := identityLink{UserID: user.ID, Binding: store.AuthChallengeKey(session.Token), Verification: verification,
		Kind: kind, Name: name, Issuer: issuer, DisplayName: display, Version: provider.Version}
	var requestBinding string
	if provider.OIDC != nil {
		pending.OIDCRequest = oidc.NewAuthRequest()
		requestBinding = pending.Binding
	}
	payload, err := json.Marshal(pending)
	if err != nil {
		writeIdentityError(w, err)
		return
	}
	token, err := h.Store.SaveAuthChallenge(r.Context(), identityLinkRequest, requestBinding, &user.ID, payload, time.Now().Add(identityLinkTTL))
	if err != nil {
		writeIdentityError(w, err)
		return
	}
	var redirect string
	if provider.OIDC != nil {
		pending.OIDCRequest.State = oidcLinkStatePrefix + token
		redirect = provider.OIDC.AuthURL(h.oidcRedirectURI(r, name), pending.OIDCRequest)
	} else {
		redirect, err = provider.SAML.StartLink(r.Context(), token)
		if err != nil {
			writeIdentityError(w, err)
			return
		}
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]string{"authorization_url": redirect})
}

func (h *Handler) consumeIdentityLink(r *http.Request, kind, name, token string, provider *httpx.SSOProvider) (*identityLink, error) {
	var binding string
	if kind == "oidc" {
		session := auth.SessionToken(r)
		if session == "" {
			return nil, store.ErrCredentialVerificationChanged
		}
		binding = store.AuthChallengeKey(session)
	}
	payload, err := h.Store.ConsumeAuthChallenge(r.Context(), identityLinkRequest, binding, token, time.Now())
	if err != nil {
		return nil, err
	}
	var pending identityLink
	if err := json.Unmarshal(payload, &pending); err != nil {
		return nil, err
	}
	issuer, _ := identityProviderInfo(provider)
	if pending.Kind != kind || pending.Name != name || pending.Issuer != issuer || !sameSSOVersion(pending.Version, provider.Version) {
		return nil, store.ErrSSOProviderChanged
	}
	return &pending, nil
}

func (h *Handler) approveIdentityLink(w http.ResponseWriter, r *http.Request, pending *identityLink, subject, email string) {
	if subject == "" {
		writeIdentityError(w, store.ErrExternalIdentityUnavailable)
		return
	}
	pending.Claim = store.SSOIdentityClaim{Provider: pending.Kind + ":" + pending.Name, Issuer: pending.Issuer, Subject: subject, Email: email}
	pending.OIDCRequest = oidc.AuthRequest{}
	payload, err := json.Marshal(pending)
	if err != nil {
		writeIdentityError(w, err)
		return
	}
	token, err := h.Store.SaveAuthChallenge(r.Context(), identityLinkApproval, pending.Binding, &pending.UserID, payload, time.Now().Add(identityLinkTTL))
	if err != nil {
		writeIdentityError(w, err)
		return
	}
	// The fragment stays in the browser. A cross-site SAML POST need not
	// carry its sign-in cookie, and the approval is still bound to it.
	http.Redirect(w, r, "/account#identity-link="+url.QueryEscape(token), http.StatusSeeOther)
}

func (h *Handler) PreviewIdentityLink(w http.ResponseWriter, r *http.Request) {
	h.finishIdentityLink(w, r, false)
}

func (h *Handler) ConfirmIdentityLink(w http.ResponseWriter, r *http.Request) {
	h.finishIdentityLink(w, r, true)
}

func (h *Handler) finishIdentityLink(w http.ResponseWriter, r *http.Request, confirm bool) {
	w.Header().Set("Cache-Control", "no-store")
	user := auth.FromContext(r.Context())
	session := h.browserSession(w, r, user)
	if session == nil {
		return
	}
	var input struct {
		Token string `json:"token"`
	}
	if !decodeIdentityRequest(w, r, &input) {
		return
	}
	load := h.Store.ReadAuthChallenge
	if confirm {
		load = h.Store.ConsumeAuthChallenge
	}
	payload, err := load(r.Context(), identityLinkApproval, store.AuthChallengeKey(session.Token), input.Token, time.Now())
	if err != nil {
		writeIdentityError(w, err)
		return
	}
	var pending identityLink
	if err := json.Unmarshal(payload, &pending); err != nil {
		writeIdentityError(w, err)
		return
	}
	if pending.UserID != user.ID {
		writeIdentityError(w, store.ErrCredentialVerificationChanged)
		return
	}
	if !confirm {
		httpx.WriteJSON(w, http.StatusOK, map[string]string{"provider": pending.DisplayName, "email": pending.Claim.Email})
		return
	}
	provider, err := h.ResolveSSO(r.Context(), pending.Kind, pending.Name)
	if err != nil {
		httpx.WriteSSOError(w, err)
		return
	}
	issuer, _ := identityProviderInfo(provider)
	if issuer != pending.Issuer || !sameSSOVersion(pending.Version, provider.Version) {
		writeIdentityError(w, store.ErrSSOProviderChanged)
		return
	}
	identity, err := h.Store.BindSSOIdentity(r.Context(), user.ID, session.Token, pending.Verification, pending.Claim, pending.Version)
	if err != nil {
		writeIdentityError(w, err)
		return
	}
	h.Audit(r, "auth.identity.link", "user", user.ID, user.Username, map[string]any{"identity_id": identity.ID, "provider": identity.Provider})
	identity.Available = true
	httpx.WriteJSON(w, http.StatusCreated, identity)
}

func (h *Handler) UnlinkIdentity(w http.ResponseWriter, r *http.Request) {
	user := auth.FromContext(r.Context())
	session := h.browserSession(w, r, user)
	if session == nil {
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "identity_id"), 10, 64)
	if err != nil || id <= 0 {
		writeIdentityError(w, store.ErrNotFound)
		return
	}
	var input identityCredentials
	if !decodeIdentityRequest(w, r, &input) {
		return
	}
	verification, hasPassword, ok := h.identityVerification(w, r, user, session, input)
	if !ok {
		return
	}
	identities, err := h.Store.ListSSOIdentities(r.Context(), user.ID)
	if err != nil {
		writeIdentityError(w, err)
		return
	}
	methods := h.availableIdentityMethods(r, identities, id)
	if err := h.Store.UnlinkSSOIdentity(r.Context(), user.ID, id, session.Token, verification, hasPassword, methods); err != nil {
		writeIdentityError(w, err)
		return
	}
	h.Audit(r, "auth.identity.unlink", "user", user.ID, user.Username, map[string]any{"identity_id": id})
	auth.ClearCookie(w, r)
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) availableIdentityMethods(r *http.Request, identities []store.SSOIdentity, removedID int64) []store.SSOLoginMethod {
	methods := make([]store.SSOLoginMethod, 0, len(identities))
	seen := make(map[string]bool)
	for _, identity := range identities {
		if identity.ID == removedID || identity.Issuer == "" || seen[identity.Provider] {
			continue
		}
		kind, name, _ := strings.Cut(identity.Provider, ":")
		provider, err := h.ResolveSSO(r.Context(), kind, name)
		if err != nil {
			continue
		}
		issuer, _ := identityProviderInfo(provider)
		if identity.Issuer == issuer {
			methods = append(methods, store.SSOLoginMethod{Provider: identity.Provider, Issuer: issuer, Version: provider.Version})
			seen[identity.Provider] = true
		}
	}
	if issuer := h.Auth.LDAPIdentityIssuer(); issuer != "" {
		methods = append(methods, store.SSOLoginMethod{Provider: "ldap", Issuer: issuer})
	}
	return methods
}

func (h *Handler) identityVerification(w http.ResponseWriter, r *http.Request, user *store.User, session *store.Session, input identityCredentials) (string, bool, bool) {
	if input.Password != "" || time.Since(session.CreatedAt) > identityReauthTTL {
		verification, ok := h.verifyLocalCredentials(w, r, user, localCredentials(input))
		return verification, ok, ok
	}
	secret, enabled, err := h.Store.GetTOTP(r.Context(), user.ID)
	if err != nil {
		writeIdentityError(w, err)
		return "", false, false
	}
	return store.CredentialVerificationDigest(user.PasswordHash, secret, enabled), false, true
}

func identityProviderInfo(provider *httpx.SSOProvider) (issuer, display string) {
	var name string
	if provider.OIDC != nil {
		issuer, display, name = provider.OIDC.Discover.Issuer, provider.OIDC.Config.DisplayName, provider.OIDC.Config.Name
	} else {
		issuer, display, name = provider.SAML.Issuer(), provider.SAML.DisplayName(), provider.SAML.Name()
	}
	if display == "" {
		display = name
	}
	return issuer, display
}

func sameSSOVersion(a, b *store.SSOProviderVersion) bool {
	return a == nil && b == nil || a != nil && b != nil && *a == *b
}

func decodeIdentityRequest(w http.ResponseWriter, r *http.Request, target any) bool {
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 16<<10)).Decode(target); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid identity request")
		return false
	}
	return true
}

func writeIdentityError(w http.ResponseWriter, err error) {
	switch {
	case errors.Is(err, store.ErrNotFound):
		httpx.WriteError(w, http.StatusNotFound, "identity or link request is unavailable or expired")
	case errors.Is(err, store.ErrExternalAccountDisabled), errors.Is(err, store.ErrExternalIdentityUnavailable):
		httpx.WriteError(w, http.StatusForbidden, err.Error())
	case errors.Is(err, store.ErrExternalEmailInUse), errors.Is(err, store.ErrExternalIdentityInUse),
		errors.Is(err, store.ErrLastExternalLogin), errors.Is(err, store.ErrCredentialVerificationChanged), errors.Is(err, store.ErrSSOProviderChanged):
		httpx.WriteError(w, http.StatusConflict, err.Error())
	default:
		httpx.WriteError(w, http.StatusServiceUnavailable, "identity operation failed")
	}
}
