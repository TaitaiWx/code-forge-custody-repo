package admin

import (
	"encoding/json"
	"errors"
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	forgedssh "github.com/fengwenxuan/forged/internal/ssh"
	"github.com/fengwenxuan/forged/internal/store"
)

// ---------- First-run setup wizard ----------
//
// Lets a brand-new instance be initialized via the web (no shell access).
// Status: GET returns whether setup is needed; POST creates the first admin
// and *only works while no users exist*. After that the endpoint is closed.

func (h *Handler) SetupStatus(w http.ResponseWriter, r *http.Request) {
	n, err := h.Store.CountUsers(r.Context())
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"needs_setup": n == 0})
}

type setupReq struct {
	Username string `json:"username"`
	Email    string `json:"email"`
	Password string `json:"password"`
}

func (h *Handler) SetupInit(w http.ResponseWriter, r *http.Request) {
	n, err := h.Store.CountUsers(r.Context())
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if n > 0 {
		httpx.WriteError(w, http.StatusForbidden, "setup already complete")
		return
	}
	var req setupReq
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
	uid, err := h.Store.CreateInitialAdmin(r.Context(), req.Username, req.Email, req.Password)
	if errors.Is(err, store.ErrSetupComplete) {
		httpx.WriteError(w, http.StatusForbidden, "setup already complete")
		return
	}
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	// Auto-login the freshly-created admin so the wizard flows straight into the app.
	sess, _, _, err := h.Auth.Login(r.Context(), req.Username, req.Password, httpx.ClientIP(r), r.UserAgent())
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Store.RecordLogin(r.Context(), uid, httpx.ClientIP(r), r.UserAgent(), "setup", true, "")
	h.Audit(r, "site.setup", "user", uid, req.Username, map[string]any{"admin": true})
	auth.SetCookie(w, r, sess.Token, sess.ExpiresAt)
	httpx.WriteJSON(w, http.StatusOK, httpx.MeResp{
		ID: uid, Username: req.Username, Email: req.Email, IsAdmin: true,
	})
}

// ---------- SSH host fingerprint (public) ----------
//
// Lets the empty-repo onboarding panel display the host key so users can
// pre-trust it (no scary "host key changed" warning on first push).

func (h *Handler) SSHFingerprint(w http.ResponseWriter, r *http.Request) {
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
