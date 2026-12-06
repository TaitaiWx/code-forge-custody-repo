package account

import (
	"encoding/json"
	"errors"
	"net/http"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

type loginReq struct {
	Username string `json:"username"`
	Password string `json:"password"`
}

func (h *Handler) Login(w http.ResponseWriter, r *http.Request) {
	var req loginReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	sess, u, staging, err := h.Auth.Login(r.Context(), req.Username, req.Password, httpx.ClientIP(r), r.UserAgent())
	if errors.Is(err, auth.ErrTOTPRequired) {
		httpx.WriteJSON(w, http.StatusOK, map[string]any{
			"totp_required": true,
			"totp_token":    staging,
		})
		return
	}
	if err != nil {
		// Failed login: record by username (best-effort lookup; only kept for known users).
		if existing, _ := h.Store.GetUserByUsername(r.Context(), req.Username); existing != nil {
			h.Store.RecordLogin(r.Context(), existing.ID, httpx.ClientIP(r), r.UserAgent(),
				"password", false, "invalid credentials")
		}
		httpx.WriteError(w, http.StatusUnauthorized, "invalid credentials")
		return
	}
	// Round 25: 2FA enforcement. If global or any of user's orgs require 2FA
	// and the user has not set up TOTP, reject the login. They need to enable
	// 2FA via /account before they can sign in.
	if blocked, reason := h.is2FARequired(r, u); blocked {
		// Tear down the freshly-created session so the would-be user is not signed in.
		_ = h.Store.DeleteSession(r.Context(), sess.Token)
		h.Store.RecordLogin(r.Context(), u.ID, httpx.ClientIP(r), r.UserAgent(),
			"password", false, "2fa required: "+reason)
		httpx.WriteError(w, http.StatusForbidden,
			"2FA is required by your organization. Enable it on /account before signing in. ("+reason+")")
		return
	}
	h.Store.RecordLogin(r.Context(), u.ID, httpx.ClientIP(r), r.UserAgent(), "password", true, "")
	finishLogin(h, w, r, sess, u)
}

// is2FARequired returns (blocked, reason). The user is blocked if 2FA is
// required by site policy OR any of their orgs, AND they have no TOTP enrolled.
func (h *Handler) is2FARequired(r *http.Request, u *store.User) (bool, string) {
	_, enabled, _ := h.Store.GetTOTP(r.Context(), u.ID)
	if enabled {
		return false, ""
	}
	if g, _ := h.Store.GetRequire2FAGlobal(r.Context()); g {
		return true, "site-wide policy"
	}
	if pol, _ := h.Store.EffectivePoliciesForUser(r.Context(), u.ID); pol != nil && pol.Require2FA {
		return true, "org policy"
	}
	return false, ""
}

type totpReq struct {
	TOTPToken string `json:"totp_token"`
	Code      string `json:"code"`
}

func (h *Handler) LoginTOTP(w http.ResponseWriter, r *http.Request) {
	var req totpReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	sess, u, method, err := h.Auth.CompleteBrowserTOTPLogin(r.Context(), req.TOTPToken, req.Code, h.passkeyBrowserBinding(r))
	if err != nil {
		if newStaging := auth.IsTOTPRetry(err); newStaging != "" {
			httpx.WriteJSON(w, http.StatusUnauthorized, map[string]any{
				"error":      "invalid code",
				"totp_token": newStaging,
			})
			return
		}
		httpx.WriteError(w, http.StatusUnauthorized, "invalid or expired 2FA token")
		return
	}
	// Login history: record successful TOTP login.
	h.Store.RecordLogin(r.Context(), u.ID, httpx.ClientIP(r), r.UserAgent(), method, true, "")
	finishLogin(h, w, r, sess, u)
}

func finishLogin(h *Handler, w http.ResponseWriter, r *http.Request, sess *store.Session, u *store.User) {
	auth.SetCookie(w, r, sess.Token, sess.ExpiresAt)
	_ = h.Store.RecordUserLogin(r.Context(), u.ID)
	verifiedAt, _ := h.Store.EmailVerifiedAt(r.Context(), u.ID)
	httpx.WriteJSON(w, http.StatusOK, httpx.MeResp{
		ID:            u.ID,
		Username:      u.Username,
		Email:         u.Email,
		IsAdmin:       u.IsAdmin,
		EmailVerified: verifiedAt != nil,
	})
}

func (h *Handler) Logout(w http.ResponseWriter, r *http.Request) {
	if c, err := r.Cookie(auth.CookieName); err == nil && c.Value != "" {
		_ = h.Auth.Logout(r.Context(), c.Value)
	}
	auth.ClearCookie(w, r)
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) Me(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "not signed in")
		return
	}
	verifiedAt, _ := h.Store.EmailVerifiedAt(r.Context(), u.ID)
	httpx.WriteJSON(w, http.StatusOK, httpx.MeResp{
		ID:            u.ID,
		Username:      u.Username,
		Email:         u.Email,
		IsAdmin:       u.IsAdmin,
		EmailVerified: verifiedAt != nil,
	})
}
