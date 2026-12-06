package pipeline

import (
	"crypto/sha256"
	"errors"
	"io"
	"net/http"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/depreport"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

func (h *Handler) UploadDependencyReport(w http.ResponseWriter, r *http.Request) {
	job, ok := h.activeCIJob(w, r)
	if !ok {
		return
	}
	data, err := io.ReadAll(http.MaxBytesReader(w, r.Body, depreport.MaxJSONBytes))
	if err != nil {
		var limit *http.MaxBytesError
		if errors.As(err, &limit) {
			httpx.WriteError(w, http.StatusRequestEntityTooLarge, "dependency report exceeds 8 MiB")
		} else {
			httpx.WriteError(w, http.StatusBadRequest, "could not read dependency report")
		}
		return
	}
	report, err := depreport.ParseOSV(data)
	if err != nil {
		httpx.WriteError(w, http.StatusUnprocessableEntity, depreport.ErrInvalidOSVReport.Error())
		return
	}
	if _, ok := h.activeCIJob(w, r); !ok {
		return
	}
	token := strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer ")
	runnerToken := ""
	if strings.HasPrefix(token, "forged_job_") {
		runnerToken = token
	}
	created, err := h.Store.AddDependencyReport(r.Context(), job.ID, runnerToken, sha256.Sum256(data), report)
	switch {
	case errors.Is(err, store.ErrDependencyReportExists):
		httpx.WriteError(w, http.StatusConflict, err.Error())
	case errors.Is(err, store.ErrNotFound):
		httpx.WriteError(w, http.StatusGone, "job is no longer running")
	case err != nil:
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not store dependency report")
	default:
		status := http.StatusOK
		if created {
			status = http.StatusCreated
		}
		httpx.WriteJSON(w, status, map[string]any{
			"job_id": job.ID, "package_count": report.PackageCount, "finding_count": report.FindingCount,
		})
	}
}

func (h *Handler) ListDependencyReports(w http.ResponseWriter, r *http.Request) {
	pipeline, ok := h.LoadPipeline(w, r, "id", false)
	if !ok {
		return
	}
	reports, err := h.Store.ListDependencyReports(r.Context(), pipeline.ID, h.DependencyRescanSource())
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not read dependency reports")
		return
	}
	w.Header().Set("Cache-Control", "private, no-store")
	httpx.WriteJSON(w, http.StatusOK, reports)
}

func (h *Handler) GetDependencyReport(w http.ResponseWriter, r *http.Request) {
	pipeline, ok := h.LoadPipeline(w, r, "id", false)
	if !ok {
		return
	}
	jobID, err := strconv.ParseInt(chi.URLParam(r, "job_id"), 10, 64)
	if err != nil || jobID <= 0 {
		httpx.WriteError(w, http.StatusBadRequest, "invalid job id")
		return
	}
	report, err := h.Store.GetDependencyReport(r.Context(), pipeline.ID, jobID, h.DependencyRescanSource())
	if errors.Is(err, store.ErrNotFound) {
		httpx.WriteError(w, http.StatusNotFound, "dependency report not found")
		return
	}
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not read dependency report")
		return
	}
	w.Header().Set("Cache-Control", "private, no-store")
	httpx.WriteJSON(w, http.StatusOK, report)
}
