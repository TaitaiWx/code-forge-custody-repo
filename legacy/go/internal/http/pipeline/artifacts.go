package pipeline

import (
	"context"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"mime"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/objectstore"
	"github.com/fengwenxuan/forged/internal/store"
)

const maxArtifactSize = 512 << 20

// CI artifact upload (called by jobs from inside a pipeline using FORGED_JOB_TOKEN).
// PUT /api/ci/artifacts/{name}  body=raw bytes
//
//	Headers: Authorization: Bearer <FORGED_JOB_TOKEN>
func (h *Handler) CIArtifactUpload(w http.ResponseWriter, r *http.Request) {
	job, ok := h.activeCIJob(w, r)
	if !ok {
		return
	}
	name := chi.URLParam(r, "name")
	if name == "" || len(name) > 200 || name == "." || name == ".." || strings.ContainsAny(name, "/\\\x00\r\n") {
		httpx.WriteError(w, http.StatusBadRequest, "invalid name")
		return
	}
	var dir string
	if h.ObjectStorage == nil {
		dir = filepath.Join(h.ArtifactsDir, strconv.FormatInt(job.PipelineID, 10), strconv.FormatInt(job.ID, 10))
		if err := os.MkdirAll(dir, 0o755); err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, "could not prepare artifact storage")
			return
		}
	}
	f, err := os.CreateTemp(dir, "artifact-")
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	full := f.Name()
	keepLocal := false
	defer func() {
		_ = f.Close()
		if !keepLocal {
			_ = os.Remove(full)
		}
	}()
	size, err := io.Copy(f, http.MaxBytesReader(w, r.Body, maxArtifactSize))
	if err != nil {
		var limit *http.MaxBytesError
		if errors.As(err, &limit) {
			httpx.WriteError(w, http.StatusRequestEntityTooLarge, "artifact exceeds 512 MiB")
		} else {
			httpx.WriteError(w, http.StatusInternalServerError, "could not write artifact")
		}
		return
	}
	pipeline, err := h.Store.GetPipeline(r.Context(), job.PipelineID)
	if err != nil {
		httpx.WriteError(w, http.StatusGone, "pipeline is no longer available")
		return
	}
	ctx, release, err := h.Store.ReserveStorage(r.Context(), pipeline.RepoID, size, "")
	if err != nil {
		if !httpx.WriteStorageError(w, err) {
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not reserve artifact storage")
		}
		return
	}
	defer release()
	location, err := store.CIArtifactKey(job.PipelineID, job.ID, full)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not resolve artifact location")
		return
	}
	var sharedKey string
	if h.ObjectStorage == nil {
		if err := errors.Join(f.Sync(), f.Close()); err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, "could not save artifact")
			return
		}
	} else {
		sharedKey, err = store.SharedArtifactKey(job.PipelineID, job.ID, full)
		if err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, "could not resolve shared artifact location")
			return
		}
		if _, err := f.Seek(0, io.SeekStart); err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, "could not read staged artifact")
			return
		}
		if err := h.ObjectStorage.Put(r.Context(), sharedKey, f, size); err != nil {
			slog.Warn("shared artifact upload failed", "job_id", job.ID, "error", err)
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not store artifact")
			return
		}
		location = objectstore.RemotePrefix + sharedKey
	}
	cleanupSharedUpload := func() {
		if sharedKey != "" {
			cleanupCtx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), 5*time.Second)
			defer cancel()
			_ = h.ObjectStorage.Delete(cleanupCtx, sharedKey)
		}
	}
	currentJob, ok := h.activeCIJob(w, r)
	if !ok {
		cleanupSharedUpload()
		return
	}
	id, err := h.Store.AddArtifact(ctx, currentJob.PipelineID, currentJob.ID, name, location, size)
	if err != nil {
		if httpx.WriteStorageError(w, err) {
			cleanupSharedUpload()
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	keepLocal = sharedKey == ""
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id, "size": size})
}

func (h *Handler) activeCIJob(w http.ResponseWriter, r *http.Request) (*store.Job, bool) {
	return h.ciJobInState(w, r, "running")
}

func (h *Handler) ciJobInState(w http.ResponseWriter, r *http.Request, state string) (*store.Job, bool) {
	token, ok := strings.CutPrefix(r.Header.Get("Authorization"), "Bearer ")
	if !ok || token == "" {
		httpx.WriteError(w, http.StatusUnauthorized, "job token required")
		return nil, false
	}
	ctx := r.Context()
	var id int64
	if strings.HasPrefix(token, "forged_job_") {
		if state == "success" {
			id, _ = h.Store.SuccessfulRunnerJobForToken(ctx, token)
		} else {
			id, _ = h.Store.ActiveRunnerJobForToken(ctx, token)
		}
	} else if h.CI != nil {
		id = h.CI.VerifyJobToken(token)
	}
	if id <= 0 {
		httpx.WriteError(w, http.StatusUnauthorized, "invalid job token")
		return nil, false
	}
	job, err := h.Store.GetJob(ctx, id)
	if err != nil || job.Status != state {
		httpx.WriteError(w, http.StatusGone, "job is not in the required state")
		return nil, false
	}
	return job, true
}

func (h *Handler) ArtifactDownloadByName(w http.ResponseWriter, r *http.Request) {
	job, ok := h.activeCIJob(w, r)
	if !ok {
		return
	}
	a, err := h.Store.GetPipelineArtifactByName(r.Context(), job.PipelineID, chi.URLParam(r, "name"))
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "artifact not found")
		return
	}
	h.sendArtifact(w, r, a)
}

func (h *Handler) ListArtifacts(w http.ResponseWriter, r *http.Request) {
	pipeline, ok := h.LoadPipeline(w, r, "id", false)
	if !ok {
		return
	}
	arts, err := h.Store.ListArtifacts(r.Context(), pipeline.ID)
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
	if err != nil || h.Store.IsRepoDeleted(r.Context(), repo.ID) {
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
	h.sendArtifact(w, r, a)
}

func (h *Handler) sendArtifact(w http.ResponseWriter, r *http.Request, a *store.Artifact) {
	key, err := store.CIArtifactKey(a.PipelineID, a.JobID, a.StoragePath)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "invalid artifact location")
		return
	}
	localKey := filepath.ToSlash(key)
	f, size, err := objectstore.Open(r.Context(), h.ObjectStorage, a.StoragePath, "artifacts/"+localKey, h.ArtifactsDir, localKey)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			httpx.WriteError(w, http.StatusNotFound, "artifact not found")
		} else {
			slog.Warn("artifact could not be opened", "artifact_id", a.ID, "error", err)
			httpx.WriteError(w, http.StatusServiceUnavailable, "artifact storage unavailable")
		}
		return
	}
	defer f.Close()
	if size != a.SizeBytes {
		httpx.WriteError(w, http.StatusInternalServerError, "artifact size mismatch")
		return
	}
	w.Header().Set("Content-Length", strconv.FormatInt(size, 10))
	w.Header().Set("Content-Disposition", mime.FormatMediaType("attachment", map[string]string{"filename": a.Name}))
	_, _ = io.Copy(w, f)
}
