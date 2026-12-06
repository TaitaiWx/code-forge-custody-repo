package admin

import (
	"crypto/rand"
	"encoding/base64"
	"encoding/json"
	"errors"
	"net/http"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// ---------- Admin: per-user actions ----------

func (h *Handler) AdminResetPassword(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	username := chi.URLParam(r, "username")
	u, err := h.Store.GetUserByUsername(r.Context(), username)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "user not found")
		return
	}
	pw := randomPassword()
	if err := h.Store.SetUserPassword(r.Context(), u.ID, pw); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Store.RecordActivity(r.Context(), 0, auth.FromContext(r.Context()).ID,
		"admin.reset_password", map[string]any{"target": username})
	h.Audit(r, "user.reset_password", "user", u.ID, username, nil)
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"username":           username,
		"generated_password": pw,
	})
}

type adminToggleAdminReq struct {
	Admin bool `json:"admin"`
}

func (h *Handler) AdminToggleAdmin(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	username := chi.URLParam(r, "username")
	u, err := h.Store.GetUserByUsername(r.Context(), username)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "user not found")
		return
	}
	var req adminToggleAdminReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.Store.SetUserAdmin(r.Context(), u.ID, req.Admin); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	h.Store.RecordActivity(r.Context(), 0, auth.FromContext(r.Context()).ID,
		"admin.set_admin", map[string]any{"target": username, "admin": req.Admin})
	h.Audit(r, "user.set_admin", "user", u.ID, username, map[string]any{"admin": req.Admin})
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"username": username, "is_admin": req.Admin})
}

func (h *Handler) AdminDisableTOTP(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	username := chi.URLParam(r, "username")
	u, err := h.Store.GetUserByUsername(r.Context(), username)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "user not found")
		return
	}
	if err := h.Store.DisableTOTP(r.Context(), u.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Store.RecordActivity(r.Context(), 0, auth.FromContext(r.Context()).ID,
		"admin.disable_totp", map[string]any{"target": username})
	h.Audit(r, "user.disable_2fa", "user", u.ID, username, nil)
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) AdminRevokePasskeys(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	user, err := h.Store.GetUserByUsername(r.Context(), chi.URLParam(r, "username"))
	if err == nil {
		var count int64
		count, err = h.Store.RevokeUserPasskeys(r.Context(), user.ID)
		if err == nil {
			h.Audit(r, "user.passkeys.revoke_all", "user", user.ID, user.Username, map[string]any{"passkeys_revoked": count})
			w.WriteHeader(http.StatusNoContent)
			return
		}
	}
	if errors.Is(err, store.ErrNotFound) {
		httpx.WriteError(w, http.StatusNotFound, "user not found")
		return
	}
	httpx.WriteError(w, http.StatusServiceUnavailable, "could not revoke passkeys")
}

// ---------- Admin: create user via web ----------

type adminCreateUserReq struct {
	Username string `json:"username"`
	Email    string `json:"email"`
	Password string `json:"password"` // empty → server generates one
	Admin    bool   `json:"admin"`
}

type adminCreateUserResp struct {
	ID                int64  `json:"id"`
	Username          string `json:"username"`
	Email             string `json:"email"`
	IsAdmin           bool   `json:"is_admin"`
	GeneratedPassword string `json:"generated_password,omitempty"` // present when caller didn't supply one
}

func (h *Handler) AdminCreateUser(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	var req adminCreateUserReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	req.Username = strings.TrimSpace(req.Username)
	req.Email = strings.TrimSpace(req.Email)
	if req.Username == "" || req.Email == "" {
		httpx.WriteError(w, http.StatusBadRequest, "username and email required")
		return
	}
	pw := req.Password
	generated := false
	if pw == "" {
		pw = randomPassword()
		generated = true
	} else if len(pw) < 8 {
		httpx.WriteError(w, http.StatusBadRequest, "password too short (min 8)")
		return
	}
	uid, err := h.Store.CreateUser(r.Context(), req.Username, req.Email, pw, req.Admin)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	resp := adminCreateUserResp{ID: uid, Username: req.Username, Email: req.Email, IsAdmin: req.Admin}
	if generated {
		resp.GeneratedPassword = pw
	}
	h.Audit(r, "user.create", "user", uid, req.Username, map[string]any{"email": req.Email, "is_admin": req.Admin})
	httpx.WriteJSON(w, http.StatusCreated, resp)
}

// ---------- helpers ----------

// randomPassword generates a 16-char URL-safe password (~96 bits entropy).
func randomPassword() string {
	b := make([]byte, 12)
	_, _ = rand.Read(b)
	return base64.RawURLEncoding.EncodeToString(b)
}
