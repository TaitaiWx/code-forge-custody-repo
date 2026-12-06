package account

import (
	"encoding/json"
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// ---------- Public registration ----------

type registerReq struct {
	Username string `json:"username"`
	Email    string `json:"email"`
	Password string `json:"password"`
}

func (h *Handler) Register(w http.ResponseWriter, r *http.Request) {
	ss, err := h.Store.GetSiteSettings(r.Context())
	if err != nil || !ss.AllowRegistration {
		httpx.WriteError(w, http.StatusForbidden, "registration is disabled on this instance")
		return
	}
	var req registerReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	req.Username = strings.TrimSpace(req.Username)
	req.Email = strings.TrimSpace(req.Email)
	if req.Username == "" || req.Email == "" || len(req.Password) < 8 {
		httpx.WriteError(w, http.StatusBadRequest, "username, email, and password (>=8 chars) required")
		return
	}
	uid, err := h.Store.CreateUser(r.Context(), req.Username, req.Email, req.Password, false)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	// Auto-login for nicer UX. The user can verify email separately.
	sess, _, _, err := h.Auth.Login(r.Context(), req.Username, req.Password, httpx.ClientIP(r), r.UserAgent())
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	auth.SetCookie(w, r, sess.Token, sess.ExpiresAt)
	// Trigger an email verification (best-effort).
	if h.Notify != nil && h.Notify.MailerEnabled() {
		if tok, err := h.Store.CreateEmailVerification(r.Context(), uid, req.Email); err == nil {
			link := h.AccountMailBaseURL(r) + "/verify-email?token=" + tok
			u, _ := h.Store.GetUserByID(r.Context(), uid)
			_ = h.Notify.SendEmailVerification(r.Context(), u, link)
		}
	}
	httpx.WriteJSON(w, http.StatusOK, httpx.MeResp{
		ID: uid, Username: req.Username, Email: req.Email, IsAdmin: false,
	})
}
