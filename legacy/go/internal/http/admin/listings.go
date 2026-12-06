package admin

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// parseTimeOrZero best-effort parses an ISO 8601 / SQLite ts string.
func parseTimeOrZero(s string) time.Time {
	for _, layout := range []string{
		time.RFC3339Nano,
		time.RFC3339,
		"2006-01-02T15:04:05Z",
		"2006-01-02 15:04:05",
	} {
		if t, err := time.Parse(layout, s); err == nil {
			return t
		}
	}
	return time.Time{}
}

// pageParams reads ?limit=...&offset=... with sane caps.
func pageParams(r *http.Request, defaultLimit, maxLimit int) (limit, offset int) {
	limit = defaultLimit
	if v := r.URL.Query().Get("limit"); v != "" {
		if n, err := strconv.Atoi(v); err == nil && n > 0 {
			limit = n
		}
	}
	if limit > maxLimit {
		limit = maxLimit
	}
	if v := r.URL.Query().Get("offset"); v != "" {
		if n, err := strconv.Atoi(v); err == nil && n >= 0 {
			offset = n
		}
	}
	return limit, offset
}

func (h *Handler) AdminUsers(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	limit, offset := pageParams(r, 50, 200)
	var total int
	_ = h.Store.DB().QueryRowContext(r.Context(), `SELECT COUNT(*) FROM users WHERE deleted_at = ''`).Scan(&total)
	rows, err := h.Store.DB().QueryContext(r.Context(),
		`SELECT id, username, email, is_admin, created_at, COALESCE(last_login_at, '')
		 FROM users WHERE deleted_at = '' ORDER BY id LIMIT ? OFFSET ?`,
		limit, offset)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	defer rows.Close()
	items := []map[string]any{}
	for rows.Next() {
		var id int64
		var username, email, created, lastLogin string
		var isAdmin int
		if err := rows.Scan(&id, &username, &email, &isAdmin, &created, &lastLogin); err != nil {
			continue
		}
		items = append(items, map[string]any{
			"id": id, "username": username, "email": email,
			"is_admin":      isAdmin != 0,
			"created_at":    created,
			"last_login_at": lastLogin,
		})
	}
	if err := rows.Err(); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not finish reading users")
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"items": items, "total": total, "limit": limit, "offset": offset})
}

func (h *Handler) AdminRepos(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	limit, offset := pageParams(r, 50, 200)
	var total int
	_ = h.Store.DB().QueryRowContext(r.Context(), `SELECT COUNT(*) FROM repos`).Scan(&total)
	rows, err := h.Store.DB().QueryContext(r.Context(), `
		SELECT r.id, r.owner_id, COALESCE(o.name, u.username) AS namespace, r.org_id,
		       r.name, r.description, r.is_private, r.is_archived, r.wiki_enabled,
		       r.parent_id, r.default_branch, r.created_at, r.updated_at
		FROM repos r
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		ORDER BY r.updated_at DESC LIMIT ? OFFSET ?`, limit, offset)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	defer rows.Close()
	items := []httpx.RepoDTO{}
	for rows.Next() {
		var rp store.Repo
		var orgID sql.NullInt64
		var parentID sql.NullInt64
		var created, updated string
		var isPriv, isArch, wiki int
		if err := rows.Scan(&rp.ID, &rp.OwnerID, &rp.OwnerUsername, &orgID,
			&rp.Name, &rp.Description, &isPriv, &isArch, &wiki,
			&parentID, &rp.DefaultBranch, &created, &updated); err != nil {
			continue
		}
		rp.IsPrivate = isPriv != 0
		rp.IsArchived = isArch != 0
		rp.WikiEnabled = wiki != 0
		if orgID.Valid {
			v := orgID.Int64
			rp.OrgID = &v
		}
		if parentID.Valid {
			v := parentID.Int64
			rp.ParentID = &v
		}
		rp.UpdatedAt = parseTimeOrZero(updated)
		items = append(items, httpx.ToRepoDTO(&rp))
	}
	if err := rows.Err(); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not finish reading repositories")
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"items": items, "total": total, "limit": limit, "offset": offset})
}

func (h *Handler) AdminActivity(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	limit, offset := pageParams(r, 100, 500)
	var total int
	_ = h.Store.DB().QueryRowContext(r.Context(), `SELECT COUNT(*) FROM activity_log`).Scan(&total)
	rows, err := h.Store.DB().QueryContext(r.Context(), `
		SELECT a.id, a.repo_id, a.actor_id, COALESCE(u.username, ''), a.kind, a.payload, a.created_at
		FROM activity_log a
		LEFT JOIN users u ON u.id = a.actor_id
		ORDER BY a.created_at DESC LIMIT ? OFFSET ?`, limit, offset)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	defer rows.Close()
	type row struct {
		ID        int64          `json:"id"`
		Actor     string         `json:"actor"`
		Kind      string         `json:"kind"`
		Payload   map[string]any `json:"payload"`
		CreatedAt string         `json:"created_at"`
	}
	items := []row{}
	for rows.Next() {
		var r row
		var rid, aid sql.NullInt64
		var payload string
		if err := rows.Scan(&r.ID, &rid, &aid, &r.Actor, &r.Kind, &payload, &r.CreatedAt); err != nil {
			continue
		}
		_ = json.Unmarshal([]byte(payload), &r.Payload)
		items = append(items, r)
	}
	if err := rows.Err(); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not finish reading activity")
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"items": items, "total": total, "limit": limit, "offset": offset})
}

func (h *Handler) AdminDeleteUser(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	username := chi.URLParam(r, "username")
	u, err := h.Store.GetUserByUsername(r.Context(), username)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "not found")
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
		switch {
		case errors.Is(err, store.ErrNotFound):
			httpx.WriteError(w, http.StatusNotFound, "user not found")
		case errors.Is(err, store.ErrLastAdministrator):
			httpx.WriteError(w, http.StatusConflict, err.Error())
		default:
			httpx.WriteError(w, http.StatusInternalServerError, "could not close account")
		}
		return
	}
	h.Audit(r, "user.delete", "user", u.ID, username, nil)
	w.WriteHeader(http.StatusNoContent)
}
