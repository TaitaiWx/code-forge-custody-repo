package http

import (
	"context"
	"encoding/json"
	"net/http"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// /api/topics/popular — public list for explore/search.
func (h *Handler) handlePopularTopics(w http.ResponseWriter, r *http.Request) {
	limit := httpx.AtoiDefault(r.URL.Query().Get("limit"), 30)
	out, err := h.Store.PopularTopics(r.Context(), limit)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if out == nil {
		out = []store.TopicCount{}
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

// /api/topics/{topic} — list public repos by topic.
func (h *Handler) handleReposByTopic(w http.ResponseWriter, r *http.Request) {
	topic := chi.URLParam(r, "topic")
	limit := httpx.AtoiDefault(r.URL.Query().Get("limit"), 50)
	repos, err := h.Store.ListReposByTopic(r.Context(), topic, limit)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]map[string]any, 0, len(repos))
	for _, r := range repos {
		out = append(out, map[string]any{
			"id": r.ID, "owner": r.OwnerUsername, "name": r.Name,
			"description": r.Description, "updated_at": r.UpdatedAt,
		})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

// =============================================================================
// Global activity timeline
// =============================================================================

func (h *Handler) handleGlobalActivity(w http.ResponseWriter, r *http.Request) {
	limit := httpx.AtoiDefault(r.URL.Query().Get("limit"), 50)
	rows, err := h.Store.ListGlobalActivity(r.Context(), limit)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if rows == nil {
		rows = []store.GlobalActivityRow{}
	}
	httpx.WriteJSON(w, http.StatusOK, rows)
}

// =============================================================================
// Cross-fork PR: list compatible source repos (forks of this repo) for the
// "compare across forks" UI.
// =============================================================================

func (h *Handler) handleListForkSources(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	// Source candidates: this repo + all forks of it (or, if this IS a fork,
	// the parent + the parent's forks).
	rootID := repo.ID
	if repo.ParentID != nil {
		rootID = *repo.ParentID
	}
	root, err := h.Store.GetRepoByID(r.Context(), rootID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	forks, _ := h.Store.ListForksOfRepo(r.Context(), rootID)
	out := []map[string]any{
		{"id": root.ID, "owner": root.OwnerUsername, "name": root.Name, "is_root": true},
	}
	viewer := auth.FromContext(r.Context())
	for _, f := range forks {
		// Hide private forks unless the viewer can see them.
		if f.IsPrivate {
			if viewer == nil {
				continue
			}
			if !h.Store.CanWrite(r.Context(), f, viewer.ID, viewer.IsAdmin) && f.OwnerID != viewer.ID {
				continue
			}
		}
		out = append(out, map[string]any{
			"id": f.ID, "owner": f.OwnerUsername, "name": f.Name, "is_root": false,
		})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type crossForkPRReq struct {
	Title        string `json:"title"`
	Description  string `json:"description"`
	SourceOwner  string `json:"source_owner"`
	SourceName   string `json:"source_name"`
	SourceBranch string `json:"source_branch"`
	TargetBranch string `json:"target_branch"`
}

// POST /api/repos/{owner}/{name}/cross-fork-prs — create a PR whose head ref
// lives in a different repo (the source must be a fork that shares lineage
// with the target).
func (h *Handler) handleCreateCrossForkPR(w http.ResponseWriter, r *http.Request) {
	target, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	var req crossForkPRReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.SourceOwner == "" || req.SourceName == "" || req.SourceBranch == "" {
		httpx.WriteError(w, http.StatusBadRequest, "source_owner + source_name + source_branch required")
		return
	}
	if req.TargetBranch == "" {
		req.TargetBranch = target.DefaultBranch
	}
	source, err := h.Store.GetRepo(r.Context(), req.SourceOwner, req.SourceName)
	if err != nil || h.Store.IsRepoDeleted(r.Context(), source.ID) {
		httpx.WriteError(w, http.StatusNotFound, "source repo not found")
		return
	}
	// Authorization: caller must be able to read the source.
	if source.IsPrivate {
		if !h.Store.CanWrite(r.Context(), source, u.ID, u.IsAdmin) && source.OwnerID != u.ID {
			httpx.WriteError(w, http.StatusForbidden, "no read access to source repo")
			return
		}
	}
	// Lineage check: source and target must share a root.
	if !sharesLineage(r.Context(), h.Store, source, target) {
		httpx.WriteError(w, http.StatusBadRequest, "source repo is not a fork of target (or its parent)")
		return
	}
	// Fetch source branch into target as refs/forks/<sourceID>/<branch>.
	destRef := h.Git.ForkRefNameFor(source.ID, req.SourceBranch)
	if err := h.Git.FetchFromRepo(target.OwnerUsername, target.Name,
		source.OwnerUsername, source.Name, req.SourceBranch, destRef); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "fetch source branch: "+err.Error())
		return
	}
	// Validate the resulting ref exists + we have a real diff.
	if _, err := h.Git.Compare(target.OwnerUsername, target.Name, req.TargetBranch, destRef); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "compare across forks: "+err.Error())
		return
	}
	pr, err := h.Store.CreatePR(r.Context(), target.ID, u.ID, req.Title, req.Description, destRef, req.TargetBranch)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	if err := h.Store.SetPRSourceRepo(r.Context(), pr.ID, source.ID); err != nil {
		// Best-effort: PR was created, just log.
		httpx.WriteJSON(w, http.StatusCreated, map[string]any{
			"pr_id": pr.ID, "warning": "source_repo_id not set: " + err.Error(),
		})
		return
	}
	h.Audit(r, "pr.cross_fork_open", "repo", target.ID,
		target.OwnerUsername+"/"+target.Name,
		map[string]any{
			"source": source.OwnerUsername + "/" + source.Name + ":" + req.SourceBranch,
			"target": req.TargetBranch, "pr_number": pr.Number,
		})
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{
		"id": pr.ID, "number": pr.Number, "head_ref": destRef,
		"source_repo": map[string]any{"id": source.ID, "owner": source.OwnerUsername, "name": source.Name},
	})
}

// sharesLineage returns true if a and b are forks of the same root, or one is
// the root of the other. Walks parent_id chains shallowly (max 3 hops).
func sharesLineage(ctx context.Context, st *store.Store, a, b *store.Repo) bool {
	rootOf := func(r *store.Repo) int64 {
		cur := r
		for i := 0; i < 3; i++ {
			if cur.ParentID == nil {
				return cur.ID
			}
			next, err := st.GetRepoByID(ctx, *cur.ParentID)
			if err != nil {
				return cur.ID
			}
			cur = next
		}
		return cur.ID
	}
	return rootOf(a) == rootOf(b)
}

// =============================================================================
// Audit log (admin-only viewer)
// =============================================================================

func (h *Handler) handleListAuditEvents(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	q := r.URL.Query()
	f := store.AuditFilter{
		Action:     q.Get("action"),
		ActorID:    int64(httpx.AtoiDefault(q.Get("actor_id"), 0)),
		TargetType: q.Get("target_type"),
		TargetID:   int64(httpx.AtoiDefault(q.Get("target_id"), 0)),
		Limit:      httpx.AtoiDefault(q.Get("limit"), 100),
		Cursor:     int64(httpx.AtoiDefault(q.Get("cursor"), 0)),
	}
	if v := q.Get("since"); v != "" {
		if t, err := time.Parse(time.RFC3339, v); err == nil {
			f.Since = t
		}
	}
	if v := q.Get("until"); v != "" {
		if t, err := time.Parse(time.RFC3339, v); err == nil {
			f.Until = t
		}
	}
	rows, err := h.Store.ListAuditEvents(r.Context(), f)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if rows == nil {
		rows = []store.AuditEvent{}
	}
	httpx.WriteJSON(w, http.StatusOK, rows)
}
