package explore

import (
	"context"
	"net/http"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// ---------- User search (autocomplete for reviewers / collaborators) ----------

type userSearchHit struct {
	Username string `json:"username"`
	Email    string `json:"email"`
	IsAdmin  bool   `json:"is_admin"`
}

func (h *Handler) UserSearch(w http.ResponseWriter, r *http.Request) {
	q := strings.TrimSpace(r.URL.Query().Get("q"))
	if q == "" {
		httpx.WriteJSON(w, http.StatusOK, []userSearchHit{})
		return
	}
	users, err := h.Store.SearchUsers(r.Context(), q, 10)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]userSearchHit, 0, len(users))
	for _, u := range users {
		out = append(out, userSearchHit{Username: u.Username, Email: u.Email, IsAdmin: u.IsAdmin})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) UserProfile(w http.ResponseWriter, r *http.Request) {
	username := chi.URLParam(r, "username")
	user, err := h.Store.GetUserByUsername(r.Context(), username)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "user not found")
		return
	}
	repos, _ := h.Store.ListReposByOwner(r.Context(), user.ID)
	starred, _ := h.Store.ListStarredRepos(r.Context(), user.ID)
	acts, _ := h.Store.ListUserActivity(r.Context(), user.ID, 30)
	visibleRepos := []httpx.RepoDTO{}
	viewer := auth.FromContext(r.Context())
	vid := int64(0)
	visAdmin := false
	if viewer != nil {
		vid = viewer.ID
		visAdmin = viewer.IsAdmin
	}
	for _, rp := range repos {
		if h.Store.CanRead(r.Context(), rp, vid, visAdmin) {
			visibleRepos = append(visibleRepos, httpx.ToRepoDTO(rp))
		}
	}
	visibleStarred := []httpx.RepoDTO{}
	for _, rp := range starred {
		if h.Store.CanRead(r.Context(), rp, vid, visAdmin) {
			visibleStarred = append(visibleStarred, httpx.ToRepoDTO(rp))
		}
	}
	// Round 26: hide email from anyone but self and admins (privacy).
	publicEmail := ""
	if viewer != nil && (viewer.ID == user.ID || viewer.IsAdmin) {
		publicEmail = user.Email
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"user": map[string]any{
			"id":         user.ID,
			"username":   user.Username,
			"email":      publicEmail,
			"is_admin":   user.IsAdmin,
			"created_at": user.CreatedAt.Format("2006-01-02T15:04:05Z"),
		},
		"repos":    visibleRepos,
		"starred":  visibleStarred,
		"activity": h.formatActivities(acts),
	})
}

// formatActivities renders activity rows for the API. Round 26 fix: many
// older RecordActivity callers didn't include {"repo": {...}} in payload,
// so the UI rendered "in a repo". We backfill from a.RepoID via repoNameCache.
func (h *Handler) formatActivities(acts []*store.Activity) []map[string]any {
	cache := map[int64]map[string]any{}
	resolveRepo := func(id int64) map[string]any {
		if v, ok := cache[id]; ok {
			return v
		}
		r, err := h.Store.GetRepoByID(context.Background(), id)
		if err != nil || r == nil {
			cache[id] = nil
			return nil
		}
		v := map[string]any{"id": r.ID, "owner": r.OwnerUsername, "name": r.Name}
		cache[id] = v
		return v
	}
	out := make([]map[string]any, 0, len(acts))
	for _, a := range acts {
		payload := a.Payload
		if payload == nil {
			payload = map[string]any{}
		}
		// Inject repo info if missing AND we know the repo_id.
		if _, has := payload["repo"]; !has && a.RepoID != nil {
			if r := resolveRepo(*a.RepoID); r != nil {
				payload["repo"] = r
			}
		}
		out = append(out, map[string]any{
			"id":         a.ID,
			"actor":      a.ActorName,
			"kind":       a.Kind,
			"payload":    payload,
			"created_at": a.CreatedAt.Format("2006-01-02T15:04:05Z"),
		})
	}
	return out
}
