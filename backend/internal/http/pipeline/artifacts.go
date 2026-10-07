package pipeline

import (
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// CI artifact upload (called by jobs from inside a pipeline using FORGED_JOB_TOKEN).
// PUT /api/ci/artifacts/{name}  body=raw bytes
//
//	Headers: Authorization: Bearer <FORGED_JOB_TOKEN>
func (h *Handler) CIArtifactUpload(w http.ResponseWriter, r *http.Request) {
	tok := strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer ")
	if tok == "" {
		httpx.WriteError(w, http.StatusUnauthorized, "missing token")
		return
	}
	jobID := h.CI.VerifyJobToken(tok)
	if jobID == 0 {
		httpx.WriteError(w, http.StatusUnauthorized, "invalid job token")
		return
	}
	job, err := h.Store.GetJob(r.Context(), jobID)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "job not found")
		return
	}
	name := chi.URLParam(r, "name")
	if name == "" || strings.ContainsAny(name, "/\\") {
		httpx.WriteError(w, http.StatusBadRequest, "invalid name")
		return
	}
	dir := filepath.Join(h.ArtifactsDir, strconv.FormatInt(job.PipelineID, 10), strconv.FormatInt(jobID, 10))
	if err := os.MkdirAll(dir, 0o755); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	full := filepath.Join(dir, name)
	f, err := os.Create(full)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	size, copyErr := io.Copy(f, r.Body)
	f.Close()
	if copyErr != nil {
		os.Remove(full)
		httpx.WriteError(w, http.StatusInternalServerError, copyErr.Error())
		return
	}
	id, err := h.Store.AddArtifact(r.Context(), job.PipelineID, jobID, name, full, size)
	if err != nil {
		os.Remove(full)
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id, "size": size})
}

func (h *Handler) ListArtifacts(w http.ResponseWriter, r *http.Request) {
	_, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	pid, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	arts, err := h.Store.ListArtifacts(r.Context(), pid)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]map[string]any, 0, len(arts))
	for _, a := range arts {
		out = append(out, map[string]any{
			"id":         a.ID,
			"name":       a.Name,
			"size":       a.SizeBytes,
			"job_id":     a.JobID,
			"created_at": a.CreatedAt.Format("2006-01-02T15:04:05Z"),
			"url":        fmt.Sprintf("/api/ci/artifacts/download/%d", a.ID),
		})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) ArtifactDownload(w http.ResponseWriter, r *http.Request) {
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	a, err := h.Store.GetArtifact(r.Context(), id)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "not found")
		return
	}
	// Permission check: lookup pipeline -> repo -> can read.
	pipe, err := h.Store.GetPipeline(r.Context(), a.PipelineID)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "pipeline missing")
		return
	}
	repo, err := h.Store.GetRepoByID(r.Context(), pipe.RepoID)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "repo missing")
		return
	}
	user := auth.FromContext(r.Context())
	uid := int64(0)
	isAdmin := false
	if user != nil {
		uid = user.ID
		isAdmin = user.IsAdmin
	}
	if !h.Store.CanRead(r.Context(), repo, uid, isAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "forbidden")
		return
	}
	f, err := os.Open(a.StoragePath)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "missing on disk")
		return
	}
	defer f.Close()
	w.Header().Set("Content-Length", strconv.FormatInt(a.SizeBytes, 10))
	w.Header().Set("Content-Disposition", `attachment; filename="`+a.Name+`"`)
	_, _ = io.Copy(w, f)
}
