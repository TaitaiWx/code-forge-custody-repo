package http

import (
	"encoding/json"
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- Account settings (current user only) ---

type updateAccountReq struct {
	Email string `json:"email"`
}

func (h *Handler) handleUpdateAccount(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req updateAccountReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.Email == "" || !strings.Contains(req.Email, "@") {
		httpx.WriteError(w, http.StatusBadRequest, "valid email required")
		return
	}
	_, err := h.Store.DB().ExecContext(r.Context(),
		`UPDATE users SET email = ?, updated_at = ? WHERE id = ?`,
		req.Email, nowUTCStr(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out, _ := h.Store.GetUserByID(r.Context(), u.ID)
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"id": out.ID, "username": out.Username, "email": out.Email, "is_admin": out.IsAdmin,
	})
}

type changePasswordReq struct {
	Current string `json:"current"`
	New     string `json:"new"`
}

func (h *Handler) handleChangePassword(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req changePasswordReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if !store.VerifyPassword(req.Current, u.PasswordHash) {
		httpx.WriteError(w, http.StatusForbidden, "current password incorrect")
		return
	}
	if len(req.New) < 8 {
		httpx.WriteError(w, http.StatusBadRequest, "new password must be at least 8 chars")
		return
	}
	hash, err := store.HashPassword(req.New)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	_, err = h.Store.DB().ExecContext(r.Context(),
		`UPDATE users SET password_hash = ?, updated_at = ? WHERE id = ?`,
		hash, nowUTCStr(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) handleDeleteAccount(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req changePasswordReq // reuse struct: 'current' = password
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if !store.VerifyPassword(req.Current, u.PasswordHash) {
		httpx.WriteError(w, http.StatusForbidden, "password incorrect")
		return
	}
	if u.IsAdmin {
		// Disallow deleting last admin (basic safety)
		users, _ := h.Store.ListUsers(r.Context())
		admins := 0
		for _, x := range users {
			if x.IsAdmin {
				admins++
			}
		}
		if admins <= 1 {
			httpx.WriteError(w, http.StatusBadRequest, "cannot delete the only admin")
			return
		}
	}
	_, err := h.Store.DB().ExecContext(r.Context(), `DELETE FROM users WHERE id = ?`, u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	auth.ClearCookie(w, r)
	w.WriteHeader(http.StatusNoContent)
}

// --- helpers ---

func nowUTCStr() string {
	return store.NowUTCExternal()
}
