package account

import (
	"encoding/json"
	"net/http"
	"time"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// --- 2FA TOTP ---

type totpEnrollResp struct {
	Secret string `json:"secret"`
	URL    string `json:"otpauth_url"`
}

func (h *Handler) TOTPStatus(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	_, enabled, _ := h.Store.GetTOTP(r.Context(), u.ID)
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"enabled": enabled})
}

func (h *Handler) TOTPEnroll(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	secret, err := auth.GenerateSecret()
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	// Store as not-yet-enabled — will flip to enabled after verify.
	if err := h.Store.SetTOTPSecret(r.Context(), u.ID, secret, false); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, totpEnrollResp{
		Secret: secret,
		URL:    auth.OTPAuthURL("forged", u.Username, secret),
	})
}

type totpVerifyReq struct {
	Code string `json:"code"`
}

func (h *Handler) TOTPVerify(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	secret, _, _ := h.Store.GetTOTP(r.Context(), u.ID)
	if secret == "" {
		httpx.WriteError(w, http.StatusBadRequest, "no enrollment in progress; call /enroll first")
		return
	}
	var req totpVerifyReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if !auth.VerifyCode(secret, req.Code, time.Now()) {
		httpx.WriteError(w, http.StatusForbidden, "code did not match")
		return
	}
	if err := h.Store.SetTOTPSecret(r.Context(), u.ID, secret, true); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	// Generate 10 one-shot recovery codes; surface in the response so the
	// user can save them. Subsequent calls to /account/totp/recovery-codes
	// regenerate (and invalidate the old set).
	codes, err := h.Store.GenerateTOTPRecoveryCodes(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "auth.2fa_enable", "user", u.ID, u.Username, nil)
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"recovery_codes": codes})
}

func (h *Handler) TOTPDisable(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req totpVerifyReq // reuse: code field
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	secret, enabled, _ := h.Store.GetTOTP(r.Context(), u.ID)
	if !enabled {
		httpx.WriteError(w, http.StatusBadRequest, "2FA not enabled")
		return
	}
	if !auth.VerifyCode(secret, req.Code, time.Now()) {
		httpx.WriteError(w, http.StatusForbidden, "code did not match")
		return
	}
	if err := h.Store.SetTOTPSecret(r.Context(), u.ID, "", false); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "auth.2fa_disable", "user", u.ID, u.Username, nil)
	w.WriteHeader(http.StatusNoContent)
}
