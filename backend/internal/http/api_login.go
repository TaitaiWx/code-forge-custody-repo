package http

import (
	"context"
	"encoding/json"
	"net/http"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/ai"
	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	forgedssh "github.com/fengwenxuan/forged/internal/ssh"
)

// ---------- SSH host fingerprint (public) ----------
//
// Lets the empty-repo onboarding panel display the host key so users can
// pre-trust it (no scary "host key changed" warning on first push).

func (h *Handler) handleSSHFingerprint(w http.ResponseWriter, r *http.Request) {
	if h.HostKeyPath == "" {
		httpx.WriteJSON(w, http.StatusOK, map[string]any{"fingerprint": "", "public_key": ""})
		return
	}
	fp, pub, err := forgedssh.HostFingerprint(h.HostKeyPath)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"fingerprint": fp,
		"public_key":  strings.TrimSpace(pub),
		"host":        h.SSHAddr,
	})
}

// ---------- Admin: test SMTP + test AI ----------

type testSMTPReq struct {
	To string `json:"to"`
}

func (h *Handler) handleTestSMTP(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	if h.Notify == nil || !h.Notify.MailerEnabled() {
		httpx.WriteError(w, http.StatusBadRequest, "SMTP not configured (set FORGED_SMTP_HOST etc.)")
		return
	}
	var req testSMTPReq
	_ = json.NewDecoder(r.Body).Decode(&req)
	to := strings.TrimSpace(req.To)
	if to == "" {
		// Default to the admin's own email.
		u := auth.FromContext(r.Context())
		to = u.Email
	}
	body := "This is a test email from forged. If you received it, SMTP is configured correctly.\n\n-- forged"
	if err := h.Notify.SendTestEmail(to, "[forged] SMTP test", body); err != nil {
		httpx.WriteError(w, http.StatusBadGateway, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"sent": true, "to": to})
}

func (h *Handler) handleTestAI(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	if h.AI == nil || !h.AI.Enabled() {
		httpx.WriteError(w, http.StatusBadRequest, "AI provider not configured (set FORGED_AI_API_KEY etc.)")
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 15*time.Second)
	defer cancel()
	reply, err := h.AI.Chat(ctx, []ai.Message{
		{Role: "user", Content: "Reply with the single word 'pong'."},
	})
	if err != nil {
		httpx.WriteError(w, http.StatusBadGateway, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"ok": true, "model": h.AI.Model(), "reply": reply})
}

// ---------- Login last_seen tracking ----------
//
// We don't add a new endpoint — handleLogin already calls auth.Login and we
// just record the timestamp on the user row after a successful session.
// (Last-login timestamp tracking lives in auth.Service.Login + the TOTP
// step-2 handler — we don't need a separate helper here.)
