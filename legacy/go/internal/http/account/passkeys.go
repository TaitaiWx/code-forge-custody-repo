package account

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/passkey"
	"github.com/fengwenxuan/forged/internal/store"
)

func (h *Handler) passkeysAvailable(r *http.Request) bool {
	return h.Passkeys != nil && (strings.HasPrefix(h.Passkeys.Origin(), "http://") || auth.IsHTTPSRequest(r))
}

func (h *Handler) PasskeysAvailable(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Cache-Control", "no-store")
	httpx.WriteJSON(w, http.StatusOK, map[string]bool{"available": h.passkeysAvailable(r)})
}

func (h *Handler) ListPasskeys(w http.ResponseWriter, r *http.Request) {
	user := auth.FromContext(r.Context())
	if h.browserSession(w, r, user) == nil {
		return
	}
	keys, err := h.Store.ListPasskeys(r.Context(), user.ID)
	if err != nil {
		writePasskeyError(w, err)
		return
	}
	_, totpEnabled, err := h.Store.GetTOTP(r.Context(), user.ID)
	if err != nil {
		writePasskeyError(w, err)
		return
	}
	w.Header().Set("Cache-Control", "no-store")
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"available": h.passkeysAvailable(r), "passkeys": keys, "totp_enabled": totpEnabled,
	})
}

type localCredentials struct {
	Password string `json:"password"`
	TOTPCode string `json:"totp_code"`
}

type passkeyRegistrationRequest struct {
	localCredentials
	Name string `json:"name"`
}

type passkeyFinishRequest struct {
	ChallengeID string          `json:"challenge_id"`
	Credential  json.RawMessage `json:"credential"`
}

func (h *Handler) BeginPasskeyRegistration(w http.ResponseWriter, r *http.Request) {
	if !h.requirePasskeyOrigin(w, r) {
		return
	}
	user := auth.FromContext(r.Context())
	session := h.browserSession(w, r, user)
	if session == nil {
		return
	}
	var input passkeyRegistrationRequest
	if !decodePasskeyRequest(w, r, &input) {
		return
	}
	verification, ok := h.verifyLocalCredentials(w, r, user, input.localCredentials)
	if !ok {
		return
	}
	name := strings.TrimSpace(input.Name)
	if name == "" || utf8.RuneCountInString(name) > 64 || strings.IndexFunc(name, unicode.IsControl) >= 0 {
		httpx.WriteError(w, http.StatusBadRequest, "use a passkey name between 1 and 64 characters")
		return
	}
	options, token, err := h.Passkeys.BeginRegistration(r.Context(), user, session.Token, name, verification)
	if err != nil {
		writePasskeyError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"challenge_id": token, "public_key": options.Response})
}

func (h *Handler) FinishPasskeyRegistration(w http.ResponseWriter, r *http.Request) {
	if !h.requirePasskeyOrigin(w, r) {
		return
	}
	user := auth.FromContext(r.Context())
	session := h.browserSession(w, r, user)
	if session == nil {
		return
	}
	var input passkeyFinishRequest
	if !decodePasskeyRequest(w, r, &input) {
		return
	}
	key, err := h.Passkeys.FinishRegistration(r.Context(), user, session.Token, input.ChallengeID, input.Credential)
	if err != nil {
		writePasskeyError(w, err)
		return
	}
	h.Audit(r, "auth.passkey.register", "user", user.ID, user.Username, map[string]any{"passkey_id": key.ID})
	httpx.WriteJSON(w, http.StatusCreated, key)
}

func (h *Handler) DeletePasskey(w http.ResponseWriter, r *http.Request) {
	user := auth.FromContext(r.Context())
	session := h.browserSession(w, r, user)
	if session == nil {
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "passkey_id"), 10, 64)
	if err != nil || id <= 0 {
		httpx.WriteError(w, http.StatusNotFound, "passkey not found")
		return
	}
	var input localCredentials
	if !decodePasskeyRequest(w, r, &input) {
		return
	}
	verification, ok := h.verifyLocalCredentials(w, r, user, input)
	if !ok {
		return
	}
	if err := h.Store.DeletePasskey(r.Context(), user.ID, id, session.Token, verification); err != nil {
		writePasskeyError(w, err)
		return
	}
	h.Audit(r, "auth.passkey.revoke", "user", user.ID, user.Username, map[string]any{"passkey_id": id})
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) BeginPasskeyLogin(w http.ResponseWriter, r *http.Request) {
	browser := h.passkeyLoginBrowser(w, r)
	if browser == "" {
		return
	}
	options, token, err := h.Passkeys.BeginLogin(r.Context(), browser)
	if err != nil {
		writePasskeyError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"challenge_id": token, "public_key": options.Response})
}

func (h *Handler) FinishPasskeyLogin(w http.ResponseWriter, r *http.Request) {
	browser := h.passkeyLoginBrowser(w, r)
	if browser == "" {
		return
	}
	var input passkeyFinishRequest
	if !decodePasskeyRequest(w, r, &input) {
		return
	}
	user, passkeyID, err := h.Passkeys.FinishLogin(r.Context(), browser, input.ChallengeID, input.Credential)
	if err != nil {
		writePasskeyError(w, err)
		return
	}
	ip, agent := httpx.ClientIP(r), r.UserAgent()
	if blocked, reason := h.is2FARequired(r, user); blocked {
		h.Store.RecordLogin(r.Context(), user.ID, ip, agent, "passkey", false, "2fa required: "+reason)
		httpx.WriteError(w, http.StatusForbidden, "an authenticator code is required by "+reason)
		return
	}
	session, user, staging, err := h.Auth.CompletePasskeyLogin(r.Context(), user, passkeyID, ip, agent, browser)
	if errors.Is(err, auth.ErrTOTPRequired) {
		httpx.WriteJSON(w, http.StatusOK, map[string]any{"totp_required": true, "totp_token": staging})
		return
	}
	if err != nil {
		writePasskeyError(w, err)
		return
	}
	h.Store.RecordLogin(r.Context(), user.ID, ip, agent, "passkey", true, "")
	finishLogin(h, w, r, session, user)
}

func (h *Handler) requirePasskeyOrigin(w http.ResponseWriter, r *http.Request) bool {
	w.Header().Set("Cache-Control", "no-store")
	if !h.passkeysAvailable(r) {
		httpx.WriteError(w, http.StatusServiceUnavailable, "passkeys require the configured Forge browser URL")
		return false
	}
	if origin := r.Header.Get("Origin"); origin != "" && origin != h.Passkeys.Origin() {
		httpx.WriteError(w, http.StatusForbidden, "open Forge using its configured browser URL")
		return false
	}
	return true
}

func (h *Handler) passkeyLoginBrowser(w http.ResponseWriter, r *http.Request) string {
	if !h.requirePasskeyOrigin(w, r) {
		return ""
	}
	binding := h.passkeyBrowserBinding(r)
	if binding == "" {
		httpx.WriteError(w, http.StatusForbidden, "a browser session is required")
	}
	return binding
}

func (h *Handler) passkeyBrowserBinding(r *http.Request) string {
	if !h.passkeysAvailable(r) || r.Header.Get("Authorization") != "" {
		return ""
	}
	if origin := r.Header.Get("Origin"); origin != "" && origin != h.Passkeys.Origin() {
		return ""
	}
	cookie, err := r.Cookie(httpx.CSRFCookieName)
	if err != nil || cookie.Value == "" {
		return ""
	}
	return h.Passkeys.Origin() + "\x00" + cookie.Value
}

func (h *Handler) browserSession(w http.ResponseWriter, r *http.Request, user *store.User) *store.Session {
	token := auth.SessionToken(r)
	if token != "" && r.Header.Get("Authorization") == "" {
		session, err := h.Store.GetSession(r.Context(), token)
		if err == nil && session.UserID == user.ID {
			return session
		}
	}
	httpx.WriteError(w, http.StatusForbidden, "a signed-in browser session is required")
	return nil
}

func (h *Handler) verifyLocalCredentials(w http.ResponseWriter, r *http.Request, user *store.User, input localCredentials) (string, bool) {
	if !store.VerifyPassword(input.Password, user.PasswordHash) {
		httpx.WriteError(w, http.StatusForbidden, "incorrect current password")
		return "", false
	}
	secret, enabled, err := h.Store.GetTOTP(r.Context(), user.ID)
	if err != nil {
		writePasskeyError(w, err)
		return "", false
	}
	if enabled && !auth.VerifyCode(secret, strings.TrimSpace(input.TOTPCode), time.Now()) {
		httpx.WriteError(w, http.StatusForbidden, "incorrect authenticator code")
		return "", false
	}
	return store.CredentialVerificationDigest(user.PasswordHash, secret, enabled), true
}

func decodePasskeyRequest(w http.ResponseWriter, r *http.Request, into any) bool {
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, 64<<10))
	if err := decoder.Decode(into); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid passkey request")
		return false
	}
	return true
}

func writePasskeyError(w http.ResponseWriter, err error) {
	switch {
	case errors.Is(err, passkey.ErrInvalidProof):
		httpx.WriteError(w, http.StatusUnauthorized, err.Error())
	case errors.Is(err, passkey.ErrSSORequired):
		httpx.WriteError(w, http.StatusForbidden, err.Error())
	case errors.Is(err, store.ErrPasskeyExists), errors.Is(err, store.ErrPasskeyLimit), errors.Is(err, store.ErrCredentialVerificationChanged):
		httpx.WriteError(w, http.StatusConflict, err.Error())
	case errors.Is(err, store.ErrNotFound):
		httpx.WriteError(w, http.StatusNotFound, "passkey not found")
	default:
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not complete passkey operation")
	}
}
