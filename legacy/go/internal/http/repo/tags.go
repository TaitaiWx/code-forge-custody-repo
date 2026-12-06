package repo

import (
	"encoding/json"
	"errors"
	"log/slog"
	"net/http"
	"strconv"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

type tagDTO struct {
	gitsvc.Tag
	Protected bool `json:"protected"`
	CanDelete bool `json:"can_delete"`
}

func (h *Handler) ListTags(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	ctx := r.Context()
	tags, err := h.Git.Tags(repo.OwnerUsername, repo.Name)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not list tags")
		return
	}
	rules, err := h.Store.ListTagProtections(ctx, repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not read tag protection")
		return
	}
	uid, isAdmin := httpx.UIDFromAuth(r)
	canAdmin := !repo.IsArchived && h.Store.CanAdminRepoCtx(ctx, repo, uid, isAdmin)
	out := make([]tagDTO, 0, len(tags))
	for _, tag := range tags {
		access := store.EffectiveTagProtection(rules, tag.Name)
		out = append(out, tagDTO{Tag: tag, Protected: access != "", CanDelete: canAdmin && access.AllowsWriter(true)})
	}
	w.Header().Set("Cache-Control", "private, no-store")
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) CreateTag(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadTagWriteRepo(w, r)
	if !ok {
		return
	}
	var req struct {
		Name   string `json:"name"`
		Target string `json:"target"`
	}
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 8192)).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid tag request")
		return
	}
	access, ok := h.CheckTagCreationAccess(w, r, repo, req.Name)
	if !ok {
		return
	}
	if req.Target == "" {
		req.Target = "refs/heads/" + repo.DefaultBranch
	}
	ctx := r.Context()
	u := auth.FromContext(ctx)
	publish, _ := h.RepoPublisher(ctx, repo.ID, u.Username, nil)
	tag, err := h.Git.CreateTag(ctx, repo.OwnerUsername, repo.Name, req.Name, req.Target, publish)
	if err != nil {
		writeTagError(w, err)
		return
	}
	h.Audit(r, "tag.create", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"tag": tag.Name, "object_id": tag.ObjectID, "protected": access != ""})
	httpx.WriteJSON(w, http.StatusCreated, tagDTO{
		Tag: tag, Protected: access != "", CanDelete: h.Store.CanAdminRepoCtx(ctx, repo, u.ID, u.IsAdmin),
	})
}

func (h *Handler) DeleteTag(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadTagWriteRepo(w, r)
	if !ok || !h.requireTagAdministrator(w, r, repo) {
		return
	}
	ctx := r.Context()
	q := r.URL.Query()
	name, objectID := q.Get("name"), q.Get("object_id")
	access, ok := h.CheckTagCreationAccess(w, r, repo, name)
	if !ok {
		return
	}
	u := auth.FromContext(ctx)
	publish, _ := h.RepoPublisher(ctx, repo.ID, u.Username, nil)
	if err := h.Git.DeleteTag(ctx, repo.OwnerUsername, repo.Name, name, objectID, publish); err != nil {
		writeTagError(w, err)
		return
	}
	h.Audit(r, "tag.delete", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"tag": name, "object_id": objectID, "protected": access != ""})
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) loadTagWriteRepo(w http.ResponseWriter, r *http.Request) (*store.Repo, bool) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return nil, false
	}
	if repo.IsArchived {
		httpx.WriteError(w, http.StatusForbidden, "repository is archived")
		return nil, false
	}
	return repo, true
}

func (h *Handler) requireTagAdministrator(w http.ResponseWriter, r *http.Request, repo *store.Repo) bool {
	uid, isAdmin := httpx.UIDFromAuth(r)
	if h.Store.CanAdminRepoCtx(r.Context(), repo, uid, isAdmin) {
		return true
	}
	httpx.WriteError(w, http.StatusForbidden, "repository administrator required")
	return false
}

func writeTagError(w http.ResponseWriter, err error) {
	if httpx.WriteStorageError(w, err) || httpx.WriteSecretProtectionError(w, err) {
		return
	}
	switch {
	case errors.Is(err, gitsvc.ErrInvalidTagName), errors.Is(err, gitsvc.ErrInvalidTagObject):
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
	case errors.Is(err, gitsvc.ErrRefChanged):
		httpx.WriteError(w, http.StatusConflict, "tag already exists or points to a different object")
	case errors.Is(err, gitsvc.ErrNotFound):
		httpx.WriteError(w, http.StatusNotFound, "tag or target commit not found")
	default:
		slog.Warn("could not update tag", "err", err)
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not update tag")
	}
}

func (h *Handler) ListTagProtections(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok || !h.requireTagAdministrator(w, r, repo) {
		return
	}
	rules, err := h.Store.ListTagProtections(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not read tag protection")
		return
	}
	httpx.WriteJSON(w, http.StatusOK, rules)
}

func (h *Handler) UpsertTagProtection(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok || !h.requireTagAdministrator(w, r, repo) {
		return
	}
	var req struct {
		Pattern         string                `json:"pattern"`
		AllowedToCreate store.TagCreateAccess `json:"allowed_to_create"`
	}
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 8192)).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid tag rule")
		return
	}
	unlock := h.lockPushPolicyEdit(w, r, repo)
	if unlock == nil {
		return
	}
	defer unlock()
	id, err := h.Store.UpsertTagProtection(r.Context(), repo.ID, req.Pattern, req.AllowedToCreate)
	switch {
	case errors.Is(err, store.ErrInvalidTagPattern), errors.Is(err, store.ErrInvalidTagAccess):
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
	case err != nil:
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not save tag rule")
	default:
		h.Audit(r, "tag_protection.upsert", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
			map[string]any{"id": id, "pattern": req.Pattern, "allowed_to_create": req.AllowedToCreate})
		httpx.WriteJSON(w, http.StatusCreated, map[string]int64{"id": id})
	}
}

func (h *Handler) DeleteTagProtection(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok || !h.requireTagAdministrator(w, r, repo) {
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil || id <= 0 {
		httpx.WriteError(w, http.StatusBadRequest, "invalid tag rule id")
		return
	}
	unlock := h.lockPushPolicyEdit(w, r, repo)
	if unlock == nil {
		return
	}
	defer unlock()
	if err := h.Store.DeleteTagProtection(r.Context(), repo.ID, id); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "tag rule not found")
		} else {
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not remove tag rule")
		}
		return
	}
	h.Audit(r, "tag_protection.delete", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name, map[string]any{"id": id})
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) lockPushPolicyEdit(w http.ResponseWriter, r *http.Request, repo *store.Repo) func() {
	// Native receive-pack shares this lock with branch and merge queue policy edits.
	// Take it before locking the location to match transfers and receivers.
	policy, err := h.Git.LockMergeQueue(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusConflict, "repository policy is busy")
		return nil
	}
	location, _ := h.lockSettingsRepoLocation(w, r, repo, false)
	if location == nil {
		policy.Close()
		return nil
	}
	return func() {
		location.Close()
		policy.Close()
	}
}
