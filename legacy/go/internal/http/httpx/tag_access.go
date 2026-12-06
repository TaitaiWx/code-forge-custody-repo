package httpx

import (
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/store"
)

// CheckTagCreationAccess applies tag rules after repository write access has
// been authorized. Releases and tag-triggered pipelines use the same policy.
func (h *Server) CheckTagCreationAccess(w http.ResponseWriter, r *http.Request, repo *store.Repo, name string) (store.TagCreateAccess, bool) {
	ctx := r.Context()
	access, err := h.Store.TagProtectionFor(ctx, repo.ID, name)
	if err != nil {
		WriteError(w, http.StatusServiceUnavailable, "could not check tag protection")
		return "", false
	}
	uid, isAdmin := UIDFromAuth(r)
	administrator := access == store.TagAdministrators && h.Store.CanAdminRepoCtx(ctx, repo, uid, isAdmin)
	if !access.AllowsWriter(administrator) {
		WriteError(w, http.StatusForbidden, "protected tag requires an authorized publisher")
		return "", false
	}
	return access, true
}

func (h *Server) CheckPipelineTagAccess(w http.ResponseWriter, r *http.Request, repo *store.Repo, pipeline *store.Pipeline) bool {
	name, isTag := strings.CutPrefix(pipeline.Ref, "refs/tags/")
	if !isTag {
		return true
	}
	_, ok := h.CheckTagCreationAccess(w, r, repo, name)
	return ok
}
