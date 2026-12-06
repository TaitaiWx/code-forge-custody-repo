package account

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- Account settings (current user only) ---

type updateAccountReq struct {
	Email string `json:"email"`
}

func (h *Handler) UpdateAccount(w http.ResponseWriter, r *http.Request) {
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
	if err := h.Store.UpdateAccountEmail(r.Context(), u.ID, req.Email); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out, err := h.Store.GetUserByID(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"id": out.ID, "username": out.Username, "email": out.Email, "is_admin": out.IsAdmin,
	})
}

type changePasswordReq struct {
	Current string `json:"current"`
	New     string `json:"new"`
}

func (h *Handler) ChangePassword(w http.ResponseWriter, r *http.Request) {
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
	err = h.Store.ChangeAccountPassword(r.Context(), u.ID, u.PasswordHash, hash)
	if errors.Is(err, store.ErrNotFound) {
		httpx.WriteError(w, http.StatusForbidden, "current password incorrect")
		return
	}
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) DeleteAccount(w http.ResponseWriter, r *http.Request) {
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
	ctx, cancel := context.WithTimeout(r.Context(), 5*time.Second)
	defer cancel()
	mirrors, err := h.Git.LockPersonalMirrors(ctx, u.ID, true)
	if err != nil {
		httpx.WriteError(w, http.StatusConflict, "personal repository mirrors are busy; retry shortly")
		return
	}
	defer mirrors.Close()
	if err := h.Store.RetireAccount(r.Context(), u.ID); err != nil {
		if errors.Is(err, store.ErrLastAdministrator) {
			httpx.WriteError(w, http.StatusConflict, err.Error())
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, "could not close account")
		return
	}
	h.Audit(r, "user.delete", "user", u.ID, u.Username, nil)
	auth.ClearCookie(w, r)
	w.WriteHeader(http.StatusNoContent)
}

// --- helpers ---

func nowUTCStr() string {
	return store.NowUTCExternal()
}
