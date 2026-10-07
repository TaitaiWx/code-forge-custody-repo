package http

import (
	"database/sql"
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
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

// --- Fork ---

type forkReq struct {
	Name string `json:"name"` // optional rename; defaults to source name
}

func (h *Handler) handleFork(w http.ResponseWriter, r *http.Request) {
	src, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if src.OwnerID == u.ID {
		writeError(w, http.StatusBadRequest, "cannot fork your own repo into the same namespace")
		return
	}
	var req forkReq
	_ = json.NewDecoder(r.Body).Decode(&req)
	name := strings.TrimSpace(req.Name)
	if name == "" {
		name = src.Name
	}
	if !validRepoName(name) {
		writeError(w, http.StatusBadRequest, "invalid name")
		return
	}
	// Make sure user doesn't already have a repo with that name.
	if _, err := h.store.GetRepo(r.Context(), u.Username, name); err == nil {
		writeError(w, http.StatusConflict, "you already have a repo with that name")
		return
	}
	// Create DB row first so we have an ID for the on-disk path lookup.
	id, err := h.store.CreateForkRow(r.Context(), src.ID, u.ID, name, src.Description, src.IsPrivate, src.DefaultBranch)
	if err != nil {
		writeError(w, http.StatusInternalServerError, "create fork row: "+err.Error())
		return
	}
	if _, err := h.git.CloneBareTo(src.OwnerUsername, src.Name, u.Username, name); err != nil {
		_ = h.store.DeleteRepo(r.Context(), id)
		writeError(w, http.StatusInternalServerError, "clone: "+err.Error())
		return
	}
	h.store.RecordActivity(r.Context(), id, u.ID, "repo.forked", map[string]any{
		"parent": map[string]any{"owner": src.OwnerUsername, "name": src.Name},
	})
	out, _ := h.store.GetRepoByID(r.Context(), id)
	writeJSON(w, http.StatusCreated, toRepoDTO(out))
}

// --- Wiki ---

type wikiPageDTO struct {
	Name      string `json:"name"`
	UpdatedAt string `json:"updated_at"`
	UpdatedBy string `json:"updated_by"`
}

func (h *Handler) handleListWikiPages(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	pages, err := h.git.ListWikiPages(repo.OwnerUsername, repo.Name)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]wikiPageDTO, 0, len(pages))
	for _, p := range pages {
		out = append(out, wikiPageDTO{Name: p.Name, UpdatedAt: p.UpdatedAt, UpdatedBy: p.UpdatedBy})
	}
	writeJSON(w, http.StatusOK, out)
}

func (h *Handler) handleGetWikiPage(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	page := chi.URLParam(r, "page")
	content, err := h.git.ReadWikiPage(repo.OwnerUsername, repo.Name, page)
	if err != nil {
		writeError(w, http.StatusNotFound, "page not found")
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"name": page, "content": content})
}

type writeWikiReq struct {
	Content string `json:"content"`
	Message string `json:"message"`
}

func (h *Handler) handleWriteWikiPage(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	if repo.IsArchived {
		writeError(w, http.StatusForbidden, "repo is archived")
		return
	}
	page := chi.URLParam(r, "page")
	var req writeWikiReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	sha, err := h.git.WriteWikiPage(repo.OwnerUsername, repo.Name, page, req.Content, u.Username, u.Email, req.Message)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	h.store.RecordActivity(r.Context(), repo.ID, u.ID, "wiki.updated", map[string]any{"page": page, "sha": sha})
	writeJSON(w, http.StatusOK, map[string]any{"sha": sha})
}

func (h *Handler) handleDeleteWikiPage(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	page := chi.URLParam(r, "page")
	if err := h.git.DeleteWikiPage(repo.OwnerUsername, repo.Name, page, u.Username, u.Email); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

// --- Workflow dispatch (manual trigger) ---

type dispatchReq struct {
	Branch string `json:"branch"`
}

func (h *Handler) handleWorkflowDispatch(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	var req dispatchReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	branch := strings.TrimSpace(req.Branch)
	if branch == "" {
		branch = repo.DefaultBranch
	}
	// Resolve branch -> commit SHA
	branches, _ := h.git.Branches(repo.OwnerUsername, repo.Name)
	var sha string
	for _, b := range branches {
		if b.Name == branch {
			sha = b.Commit
			break
		}
	}
	if sha == "" {
		writeError(w, http.StatusNotFound, "branch not found")
		return
	}
	pid, err := h.ci.TriggerManual(r.Context(), repo, "refs/heads/"+branch, sha, u.Username)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	if pid == 0 {
		writeError(w, http.StatusNotFound, "no workflow file found at this commit")
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"pipeline_id": pid})
}

// --- Admin (site admin only) ---

func (h *Handler) requireAdmin(w http.ResponseWriter, r *http.Request) bool {
	u := auth.FromContext(r.Context())
	if u == nil || !u.IsAdmin {
		writeError(w, http.StatusForbidden, "site admin only")
		return false
	}
	return true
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

func (h *Handler) handleAdminUsers(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	limit, offset := pageParams(r, 50, 200)
	var total int
	_ = h.store.DB().QueryRowContext(r.Context(), `SELECT COUNT(*) FROM users`).Scan(&total)
	rows, err := h.store.DB().QueryContext(r.Context(),
		`SELECT id, username, email, is_admin, created_at, COALESCE(last_login_at, '') FROM users ORDER BY id LIMIT ? OFFSET ?`,
		limit, offset)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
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
	writeJSON(w, http.StatusOK, map[string]any{"items": items, "total": total, "limit": limit, "offset": offset})
}

func (h *Handler) handleAdminRepos(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	limit, offset := pageParams(r, 50, 200)
	var total int
	_ = h.store.DB().QueryRowContext(r.Context(), `SELECT COUNT(*) FROM repos`).Scan(&total)
	rows, err := h.store.DB().QueryContext(r.Context(), `
		SELECT r.id, r.owner_id, COALESCE(o.name, u.username) AS namespace, r.org_id,
		       r.name, r.description, r.is_private, r.is_archived, r.wiki_enabled,
		       r.parent_id, r.default_branch, r.created_at, r.updated_at
		FROM repos r
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		ORDER BY r.updated_at DESC LIMIT ? OFFSET ?`, limit, offset)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	defer rows.Close()
	items := []repoDTO{}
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
		items = append(items, toRepoDTO(&rp))
	}
	writeJSON(w, http.StatusOK, map[string]any{"items": items, "total": total, "limit": limit, "offset": offset})
}

func (h *Handler) handleAdminActivity(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	limit, offset := pageParams(r, 100, 500)
	var total int
	_ = h.store.DB().QueryRowContext(r.Context(), `SELECT COUNT(*) FROM activity_log`).Scan(&total)
	rows, err := h.store.DB().QueryContext(r.Context(), `
		SELECT a.id, a.repo_id, a.actor_id, COALESCE(u.username, ''), a.kind, a.payload, a.created_at
		FROM activity_log a
		LEFT JOIN users u ON u.id = a.actor_id
		ORDER BY a.created_at DESC LIMIT ? OFFSET ?`, limit, offset)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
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
	writeJSON(w, http.StatusOK, map[string]any{"items": items, "total": total, "limit": limit, "offset": offset})
}

func (h *Handler) handleAdminDeleteUser(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	username := chi.URLParam(r, "username")
	u, err := h.store.GetUserByUsername(r.Context(), username)
	if err != nil {
		writeError(w, http.StatusNotFound, "not found")
		return
	}
	_, err = h.store.DB().ExecContext(r.Context(), `DELETE FROM users WHERE id = ?`, u.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.audit(r, "user.delete", "user", u.ID, username, nil)
	w.WriteHeader(http.StatusNoContent)
}

// --- Account settings (current user only) ---

type updateAccountReq struct {
	Email string `json:"email"`
}

func (h *Handler) handleUpdateAccount(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req updateAccountReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.Email == "" || !strings.Contains(req.Email, "@") {
		writeError(w, http.StatusBadRequest, "valid email required")
		return
	}
	_, err := h.store.DB().ExecContext(r.Context(),
		`UPDATE users SET email = ?, updated_at = ? WHERE id = ?`,
		req.Email, nowUTCStr(), u.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out, _ := h.store.GetUserByID(r.Context(), u.ID)
	writeJSON(w, http.StatusOK, map[string]any{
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
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if !store.VerifyPassword(req.Current, u.PasswordHash) {
		writeError(w, http.StatusForbidden, "current password incorrect")
		return
	}
	if len(req.New) < 8 {
		writeError(w, http.StatusBadRequest, "new password must be at least 8 chars")
		return
	}
	hash, err := store.HashPassword(req.New)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	_, err = h.store.DB().ExecContext(r.Context(),
		`UPDATE users SET password_hash = ?, updated_at = ? WHERE id = ?`,
		hash, nowUTCStr(), u.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) handleDeleteAccount(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req changePasswordReq // reuse struct: 'current' = password
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if !store.VerifyPassword(req.Current, u.PasswordHash) {
		writeError(w, http.StatusForbidden, "password incorrect")
		return
	}
	if u.IsAdmin {
		// Disallow deleting last admin (basic safety)
		users, _ := h.store.ListUsers(r.Context())
		admins := 0
		for _, x := range users {
			if x.IsAdmin {
				admins++
			}
		}
		if admins <= 1 {
			writeError(w, http.StatusBadRequest, "cannot delete the only admin")
			return
		}
	}
	_, err := h.store.DB().ExecContext(r.Context(), `DELETE FROM users WHERE id = ?`, u.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	auth.ClearCookie(w, r)
	w.WriteHeader(http.StatusNoContent)
}

// --- helpers ---

func nowUTCStr() string {
	return store.NowUTCExternal()
}

// errors.Is reference so unused imports don't complain when we trim.
var _ = errors.Is
