package pipeline

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"net/http"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/ci"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

type workflowCacheScope struct {
	repoID   int64
	ref      string
	fallback string
	archived bool
}

func (h *Handler) workflowCacheScope(w http.ResponseWriter, r *http.Request, state string) (workflowCacheScope, bool) {
	job, ok := h.ciJobInState(w, r, state)
	if !ok {
		return workflowCacheScope{}, false
	}
	ctx := r.Context()
	pipeline, err := h.Store.GetPipeline(ctx, job.PipelineID)
	if err != nil {
		httpx.WriteError(w, http.StatusGone, "pipeline is no longer available")
		return workflowCacheScope{}, false
	}
	repo, err := h.Store.GetRepoByID(ctx, pipeline.RepoID)
	if err != nil || h.Store.IsRepoDeleted(ctx, pipeline.RepoID) {
		httpx.WriteError(w, http.StatusGone, "repository is no longer available")
		return workflowCacheScope{}, false
	}
	scope := workflowCacheScope{repoID: repo.ID, archived: repo.IsArchived}
	scope.ref = ci.WorkflowCacheRef(pipeline.Trigger, pipeline.Ref)
	if scope.ref != "" && repo.DefaultBranch != "" {
		scope.fallback = "refs/heads/" + repo.DefaultBranch
		if scope.fallback == scope.ref {
			scope.fallback = ""
		}
	}
	return scope, true
}

func workflowCacheVersion(scope, version string) string {
	hash := sha256.Sum256([]byte("tar-gzip-v1:" + strconv.Itoa(len(scope)) + ":" + scope + version))
	return "workflow:" + hex.EncodeToString(hash[:])
}

func validWorkflowCacheKey(key string, limit int) bool {
	return key != "" && len(key) <= limit && key == strings.TrimSpace(key) && !strings.ContainsAny(key, "\x00\r\n")
}

func (h *Handler) LookupWorkflowCache(w http.ResponseWriter, r *http.Request) {
	scope, ok := h.workflowCacheScope(w, r, "running")
	if !ok {
		return
	}
	var input struct {
		Key         string   `json:"key"`
		Version     string   `json:"version"`
		RestoreKeys []string `json:"restore_keys"`
	}
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 32<<10)).Decode(&input); err != nil ||
		!validWorkflowCacheKey(input.Key, 512) || !validWorkflowCacheKey(input.Version, 128) || len(input.RestoreKeys) > 20 {
		httpx.WriteError(w, http.StatusBadRequest, "invalid workflow cache lookup")
		return
	}
	for _, key := range input.RestoreKeys {
		if !validWorkflowCacheKey(key, 512) {
			httpx.WriteError(w, http.StatusBadRequest, "invalid restore key")
			return
		}
	}
	keys := append([]string{input.Key, input.Key}, input.RestoreKeys...)
	for _, ref := range []string{scope.ref, scope.fallback} {
		if ref == "" {
			continue
		}
		for i, key := range keys {
			entry, err := h.Store.LookupWorkflowCache(r.Context(), scope.repoID, ref, key,
				workflowCacheVersion(ref, input.Version), i > 0)
			if err != nil {
				httpx.WriteError(w, http.StatusServiceUnavailable, "workflow cache unavailable")
				return
			}
			if entry != nil {
				httpx.WriteJSON(w, http.StatusOK, cacheHitDTO(entry, entry.CacheKey != input.Key))
				return
			}
		}
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]bool{"hit": false})
}

func (h *Handler) UploadWorkflowCache(w http.ResponseWriter, r *http.Request) {
	scope, ok := h.workflowCacheScope(w, r, "success")
	if !ok {
		return
	}
	if scope.ref == "" || scope.archived {
		httpx.WriteError(w, http.StatusForbidden, "this job cannot write a workflow cache")
		return
	}
	key, version := r.URL.Query().Get("key"), r.URL.Query().Get("version")
	if !validWorkflowCacheKey(key, 512) || !validWorkflowCacheKey(version, 128) {
		httpx.WriteError(w, http.StatusBadRequest, "invalid workflow cache key or version")
		return
	}
	version = workflowCacheVersion(scope.ref, version)
	existing, err := h.Store.LookupWorkflowCache(r.Context(), scope.repoID, scope.ref, key, version, false)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "workflow cache unavailable")
		return
	}
	if existing != nil {
		httpx.WriteError(w, http.StatusConflict, store.ErrWorkflowCacheExists.Error())
		return
	}
	h.publishCacheBlob(w, r, store.CIBlobCache{
		RepoID: scope.repoID, RefScope: scope.ref, CacheKey: key, VersionHash: version,
	}, ci.MaxWorkflowCacheBytes)
}

func (h *Handler) DownloadWorkflowCache(w http.ResponseWriter, r *http.Request) {
	scope, ok := h.workflowCacheScope(w, r, "running")
	if !ok {
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil || id <= 0 {
		httpx.WriteError(w, http.StatusBadRequest, "invalid cache ID")
		return
	}
	entry, err := h.Store.GetCacheByID(r.Context(), id)
	if err != nil || entry.RepoID != scope.repoID || entry.RefScope == "" ||
		strings.HasPrefix(entry.VersionHash, "workflow-shell:") ||
		(entry.RefScope != scope.ref && entry.RefScope != scope.fallback) {
		httpx.WriteError(w, http.StatusNotFound, "workflow cache not found")
		return
	}
	h.streamCacheBlob(w, r, entry)
}
