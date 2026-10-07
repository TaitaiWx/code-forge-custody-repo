package http

import (
	"encoding/json"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// ---------- Password reset ----------

type forgotReq struct {
	Username string `json:"username"`
	Email    string `json:"email"` // optional; either field works
}

func (h *Handler) handleForgotPassword(w http.ResponseWriter, r *http.Request) {
	var req forgotReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	// Always succeed publicly to prevent username/email enumeration.
	defer w.WriteHeader(http.StatusAccepted)
	defer w.Write([]byte(`{"sent":true}`))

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
	tok, err := h.Store.CreatePasswordReset(r.Context(), u.ID)
	if err != nil {
		return
	}
	link := h.PublicBaseURL(r) + "/reset?token=" + tok
	if h.Notify != nil && h.Notify.MailerEnabled() {
		_ = h.Notify.SendPasswordReset(r.Context(), u, link)
	}
}

type resetReq struct {
	Token       string `json:"token"`
	NewPassword string `json:"new_password"`
}

func (h *Handler) handleResetPassword(w http.ResponseWriter, r *http.Request) {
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

func (h *Handler) handleSendEmailVerify(w http.ResponseWriter, r *http.Request) {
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
	link := h.PublicBaseURL(r) + "/verify-email?token=" + tok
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

func (h *Handler) handleConfirmEmailVerify(w http.ResponseWriter, r *http.Request) {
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

func (h *Handler) handleGenerateRecoveryCodes(w http.ResponseWriter, r *http.Request) {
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

func (h *Handler) handleRecoveryCodeStatus(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	unused, total := h.Store.CountTOTPRecoveryCodes(r.Context(), u.ID)
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"unused": unused, "total": total})
}

// ---------- Active sessions ----------

type sessionDTO struct {
	ID         string `json:"id"` // truncated token (first 8 hex chars)
	Current    bool   `json:"current"`
	IP         string `json:"ip"`
	UserAgent  string `json:"user_agent"`
	CreatedAt  string `json:"created_at"`
	LastSeenAt string `json:"last_seen_at"`
	ExpiresAt  string `json:"expires_at"`
}

func (h *Handler) handleListSessions(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	sessions, err := h.Store.ListSessionsForUser(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	current := auth.SessionToken(r)
	out := make([]sessionDTO, 0, len(sessions))
	for _, s := range sessions {
		out = append(out, sessionDTO{
			ID:         s.Token[:min(8, len(s.Token))],
			Current:    s.Token == current,
			IP:         s.IP,
			UserAgent:  s.UserAgent,
			CreatedAt:  s.CreatedAt.Format(time.RFC3339),
			LastSeenAt: s.LastSeenAt.Format(time.RFC3339),
			ExpiresAt:  s.ExpiresAt.Format(time.RFC3339),
		})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) handleRevokeSession(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	prefix := chi.URLParam(r, "prefix")
	if len(prefix) < 4 {
		httpx.WriteError(w, http.StatusBadRequest, "session id too short")
		return
	}
	sessions, err := h.Store.ListSessionsForUser(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	for _, s := range sessions {
		if strings.HasPrefix(s.Token, prefix) {
			if err := h.Store.DeleteSession(r.Context(), s.Token); err != nil {
				httpx.WriteError(w, http.StatusInternalServerError, err.Error())
				return
			}
			h.Audit(r, "session.revoke", "user", u.ID, u.Username, map[string]any{"prefix": prefix})
			w.WriteHeader(http.StatusNoContent)
			return
		}
	}
	httpx.WriteError(w, http.StatusNotFound, "no session matches that id")
}

func (h *Handler) handleRevokeOtherSessions(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	current := auth.SessionToken(r)
	n, err := h.Store.DeleteUserSessionsExcept(r.Context(), u.ID, current)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "session.revoke_all_others", "user", u.ID, u.Username, map[string]any{"count": n})
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"revoked": n})
}

// ---------- Webhook deliveries ----------

type deliveryDTO struct {
	ID         int64  `json:"id"`
	Event      string `json:"event"`
	Status     string `json:"status"`
	Attempts   int    `json:"attempts"`
	AttemptMax int    `json:"attempt_max"`
	LastStatus int    `json:"last_status"`
	LastError  string `json:"last_error"`
	NextRunAt  string `json:"next_run_at"`
	CreatedAt  string `json:"created_at"`
	FinishedAt string `json:"finished_at,omitempty"`
}

func (h *Handler) handleListDeliveries(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true) // requires write to see
	if !ok {
		return
	}
	idStr := chi.URLParam(r, "id")
	id, _ := strconv.ParseInt(idStr, 10, 64)
	if id == 0 {
		httpx.WriteError(w, http.StatusBadRequest, "bad webhook id")
		return
	}
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	if limit <= 0 || limit > 100 {
		limit = 30
	}
	rows, err := h.Store.ListDeliveriesForWebhook(r.Context(), id, limit)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]deliveryDTO, 0, len(rows))
	for _, d := range rows {
		dto := deliveryDTO{
			ID: d.ID, Event: d.Event, Status: d.Status,
			Attempts: d.Attempts, AttemptMax: d.AttemptMax,
			LastStatus: d.LastStatus, LastError: d.LastError,
			NextRunAt: d.NextRunAt.Format(time.RFC3339),
			CreatedAt: d.CreatedAt.Format(time.RFC3339),
		}
		if d.FinishedAt != nil {
			dto.FinishedAt = d.FinishedAt.Format(time.RFC3339)
		}
		out = append(out, dto)
	}
	_ = repo // silence
	httpx.WriteJSON(w, http.StatusOK, out)
}

func min(a, b int) int {
	if a < b {
		return a
	}
	return b
}
