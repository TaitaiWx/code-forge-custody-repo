package http

import (
	"crypto/rand"
	"encoding/base64"
	"encoding/json"
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// ---------- First-run setup wizard ----------
//
// Lets a brand-new instance be initialized via the web (no shell access).
// Status: GET returns whether setup is needed; POST creates the first admin
// and *only works while no users exist*. After that the endpoint is closed.

func (h *Handler) handleSetupStatus(w http.ResponseWriter, r *http.Request) {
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

func (h *Handler) handleSetupInit(w http.ResponseWriter, r *http.Request) {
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
	uid, err := h.Store.CreateUser(r.Context(), req.Username, req.Email, req.Password, true)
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

func (h *Handler) handleAdminCreateUser(w http.ResponseWriter, r *http.Request) {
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

// ---------- Public registration ----------

type registerReq struct {
	Username string `json:"username"`
	Email    string `json:"email"`
	Password string `json:"password"`
}

func (h *Handler) handleRegister(w http.ResponseWriter, r *http.Request) {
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
			link := h.PublicBaseURL(r) + "/verify-email?token=" + tok
			u, _ := h.Store.GetUserByID(r.Context(), uid)
			_ = h.Notify.SendEmailVerification(r.Context(), u, link)
		}
	}
	httpx.WriteJSON(w, http.StatusOK, httpx.MeResp{
		ID: uid, Username: req.Username, Email: req.Email, IsAdmin: false,
	})
}

// ---------- Site settings GET (public, surfaces allow_registration to login page) ----------

func (h *Handler) handlePublicSiteSettings(w http.ResponseWriter, r *http.Request) {
	ss, err := h.Store.GetSiteSettings(r.Context())
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	// Only publish the fields the login/register pages need.
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"site_name":          ss.SiteName,
		"allow_registration": ss.AllowRegistration,
	})
}

// ---------- Site settings PATCH (admin) ----------

type siteSettingsReq struct {
	SiteName           *string `json:"site_name,omitempty"`
	AllowRegistration  *bool   `json:"allow_registration,omitempty"`
	DefaultRepoPrivate *bool   `json:"default_repo_private,omitempty"`
}

func (h *Handler) handleAdminSiteSettings(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	if r.Method == http.MethodGet {
		ss, err := h.Store.GetSiteSettings(r.Context())
		if err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, err.Error())
			return
		}
		httpx.WriteJSON(w, http.StatusOK, ss)
		return
	}
	var req siteSettingsReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.SiteName != nil {
		_ = h.Store.SetSiteName(r.Context(), strings.TrimSpace(*req.SiteName))
	}
	if req.AllowRegistration != nil {
		_ = h.Store.SetAllowRegistration(r.Context(), *req.AllowRegistration)
	}
	if req.DefaultRepoPrivate != nil {
		_ = h.Store.SetDefaultRepoPrivate(r.Context(), *req.DefaultRepoPrivate)
	}
	ss, _ := h.Store.GetSiteSettings(r.Context())
	httpx.WriteJSON(w, http.StatusOK, ss)
}

// ---------- helpers ----------

// randomPassword generates a 16-char URL-safe password (~96 bits entropy).
func randomPassword() string {
	b := make([]byte, 12)
	_, _ = rand.Read(b)
	return base64.RawURLEncoding.EncodeToString(b)
}
