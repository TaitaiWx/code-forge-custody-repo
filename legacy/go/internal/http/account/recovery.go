package account

import (
	"encoding/json"
	"net/http"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// ---------- Password reset ----------

type forgotReq struct {
	Username string `json:"username"`
	Email    string `json:"email"` // optional; either field works
}

func (h *Handler) ForgotPassword(w http.ResponseWriter, r *http.Request) {
	var req forgotReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	// Always succeed publicly to prevent username/email enumeration.
	defer httpx.WriteJSON(w, http.StatusAccepted, map[string]bool{"sent": true})

	var u *store.User
	var err error
	if req.Username != "" {
		u, err = h.Store.GetUserByUsername(r.Context(), req.Username)
	}
	if u == nil && req.Email != "" {
		u, err = h.Store.GetUserByEmail(r.Context(), req.Email)
	}
	if err != nil || u == nil || u.Deleted {
		return
	}
	tok, err := h.Store.CreatePasswordResetForEmail(r.Context(), u.ID, u.Email)
	if err != nil {
		return
	}
	link := h.AccountMailBaseURL(r) + "/reset?token=" + tok
	if h.Notify != nil && h.Notify.MailerEnabled() {
		_ = h.Notify.SendPasswordReset(r.Context(), u, link)
	}
}

type resetReq struct {
	Token       string `json:"token"`
	NewPassword string `json:"new_password"`
}

func (h *Handler) ResetPassword(w http.ResponseWriter, r *http.Request) {
	var req resetReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if len(req.NewPassword) < 8 {
		httpx.WriteError(w, http.StatusBadRequest, "password too short (min 8)")
		return
	}
	if _, err := h.Store.ConsumePasswordReset(r.Context(), req.Token, req.NewPassword); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

// ---------- Email verification ----------

func (h *Handler) SendEmailVerify(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	tok, err := h.Store.CreateEmailVerification(r.Context(), u.ID, u.Email)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	link := h.AccountMailBaseURL(r) + "/verify-email?token=" + tok
	if h.Notify == nil || !h.Notify.MailerEnabled() {
		// In dev/no-SMTP mode return the link directly so the admin can copy it.
		httpx.WriteJSON(w, http.StatusOK, map[string]any{"sent": false, "link": link})
		return
	}
	if err := h.Notify.SendEmailVerification(r.Context(), u, link); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"sent": true})
}

func (h *Handler) ConfirmEmailVerify(w http.ResponseWriter, r *http.Request) {
	tok := r.URL.Query().Get("token")
	if tok == "" {
		var body struct {
			Token string `json:"token"`
		}
		_ = json.NewDecoder(r.Body).Decode(&body)
		tok = body.Token
	}
	if err := h.Store.ConsumeEmailVerification(r.Context(), tok); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

// ---------- TOTP recovery codes ----------

func (h *Handler) GenerateRecoveryCodes(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	_, enabled, err := h.Store.GetTOTP(r.Context(), u.ID)
	if err != nil || !enabled {
		httpx.WriteError(w, http.StatusBadRequest, "enable 2FA first")
		return
	}
	codes, err := h.Store.GenerateTOTPRecoveryCodes(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"codes": codes})
}

func (h *Handler) RecoveryCodeStatus(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	unused, total := h.Store.CountTOTPRecoveryCodes(r.Context(), u.ID)
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"unused": unused, "total": total})
}
