package http

import (
	"encoding/json"
	"net/http"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/store"
)

type loginReq struct {
	Username string `json:"username"`
	Password string `json:"password"`
}

type meResp struct {
	ID            int64  `json:"id"`
	Username      string `json:"username"`
	Email         string `json:"email"`
	IsAdmin       bool   `json:"is_admin"`
	EmailVerified bool   `json:"email_verified"`
}

func (h *Handler) handleLogin(w http.ResponseWriter, r *http.Request) {
	var req loginReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	sess, u, staging, err := h.auth.Login(r.Context(), req.Username, req.Password, clientIP(r), r.UserAgent())
	if err == auth.ErrTOTPRequired {
		writeJSON(w, http.StatusOK, map[string]any{
			"totp_required": true,
			"totp_token":    staging,
		})
		return
	}
	if err != nil {
		// Failed login: record by username (best-effort lookup; only kept for known users).
		if existing, _ := h.store.GetUserByUsername(r.Context(), req.Username); existing != nil {
			h.store.RecordLogin(r.Context(), existing.ID, clientIP(r), r.UserAgent(),
				"password", false, "invalid credentials")
		}
		writeError(w, http.StatusUnauthorized, "invalid credentials")
		return
	}
	// Round 25: 2FA enforcement. If global or any of user's orgs require 2FA
	// and the user has not set up TOTP, reject the login. They need to enable
	// 2FA via /account before they can sign in.
	if blocked, reason := h.is2FARequired(r, u); blocked {
		// Tear down the freshly-created session so the would-be user is not signed in.
		_ = h.store.DeleteSession(r.Context(), sess.Token)
		h.store.RecordLogin(r.Context(), u.ID, clientIP(r), r.UserAgent(),
			"password", false, "2fa required: "+reason)
		writeError(w, http.StatusForbidden,
			"2FA is required by your organization. Enable it on /account before signing in. ("+reason+")")
		return
	}
	h.store.RecordLogin(r.Context(), u.ID, clientIP(r), r.UserAgent(), "password", true, "")
	finishLogin(h, w, r, sess, u)
}

// is2FARequired returns (blocked, reason). The user is blocked if 2FA is
// required by site policy OR any of their orgs, AND they have no TOTP enrolled.
func (h *Handler) is2FARequired(r *http.Request, u *store.User) (bool, string) {
	_, enabled, _ := h.store.GetTOTP(r.Context(), u.ID)
	if enabled {
		return false, ""
	}
	if g, _ := h.store.GetRequire2FAGlobal(r.Context()); g {
		return true, "site-wide policy"
	}
	if pol, _ := h.store.EffectivePoliciesForUser(r.Context(), u.ID); pol != nil && pol.Require2FA {
		return true, "org policy"
	}
	return false, ""
}

type totpReq struct {
	TOTPToken string `json:"totp_token"`
	Code      string `json:"code"`
}

func (h *Handler) handleLoginTOTP(w http.ResponseWriter, r *http.Request) {
	var req totpReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	sess, u, err := h.auth.CompleteTOTPLogin(r.Context(), req.TOTPToken, req.Code)
	if err != nil {
		if newStaging := auth.IsTOTPRetry(err); newStaging != "" {
			writeJSON(w, http.StatusUnauthorized, map[string]any{
				"error":      "invalid code",
				"totp_token": newStaging,
			})
			return
		}
		writeError(w, http.StatusUnauthorized, "invalid or expired 2FA token")
		return
	}
	// Login history: record successful TOTP login.
	h.store.RecordLogin(r.Context(), u.ID, clientIP(r), r.UserAgent(), "totp", true, "")
	finishLogin(h, w, r, sess, u)
}

func finishLogin(h *Handler, w http.ResponseWriter, r *http.Request, sess *store.Session, u *store.User) {
	auth.SetCookie(w, r, sess.Token, sess.ExpiresAt)
	_ = h.store.RecordUserLogin(r.Context(), u.ID)
	verifiedAt, _ := h.store.EmailVerifiedAt(r.Context(), u.ID)
	writeJSON(w, http.StatusOK, meResp{
		ID:            u.ID,
		Username:      u.Username,
		Email:         u.Email,
		IsAdmin:       u.IsAdmin,
		EmailVerified: verifiedAt != nil,
	})
}

func (h *Handler) handleLogout(w http.ResponseWriter, r *http.Request) {
	if c, err := r.Cookie(auth.CookieName); err == nil && c.Value != "" {
		_ = h.auth.Logout(r.Context(), c.Value)
	}
	auth.ClearCookie(w, r)
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) handleMe(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		writeError(w, http.StatusUnauthorized, "not signed in")
		return
	}
	verifiedAt, _ := h.store.EmailVerifiedAt(r.Context(), u.ID)
	writeJSON(w, http.StatusOK, meResp{
		ID:            u.ID,
		Username:      u.Username,
		Email:         u.Email,
		IsAdmin:       u.IsAdmin,
		EmailVerified: verifiedAt != nil,
	})
}
