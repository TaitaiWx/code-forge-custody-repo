package http

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/version"
)

// --- Branch protection ---

type protectionDTO struct {
	ID             int64  `json:"id"`
	Pattern        string `json:"pattern"`
	RequirePR      bool   `json:"require_pr"`
	BlockForcePush bool   `json:"block_force_push"`
	BlockDeletion  bool   `json:"block_deletion"`
	CreatedAt      string `json:"created_at"`
}

func (h *Handler) handleListProtections(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanAdminRepo(repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	ps, err := h.store.ListProtections(r.Context(), repo.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]protectionDTO, 0, len(ps))
	for _, p := range ps {
		out = append(out, protectionDTO{
			ID: p.ID, Pattern: p.Pattern,
			RequirePR: p.RequirePR, BlockForcePush: p.BlockForcePush, BlockDeletion: p.BlockDeletion,
			CreatedAt: p.CreatedAt.Format("2006-01-02T15:04:05Z"),
		})
	}
	writeJSON(w, http.StatusOK, out)
}

type createProtectionReq struct {
	Pattern        string `json:"pattern"`
	RequirePR      bool   `json:"require_pr"`
	BlockForcePush bool   `json:"block_force_push"`
	BlockDeletion  bool   `json:"block_deletion"`
}

func (h *Handler) handleCreateProtection(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanAdminRepo(repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	var req createProtectionReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.Pattern == "" {
		writeError(w, http.StatusBadRequest, "pattern required")
		return
	}
	id, err := h.store.CreateProtection(r.Context(), repo.ID, req.Pattern, req.RequirePR, req.BlockForcePush, req.BlockDeletion)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.audit(r, "protection.create", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"id": id, "pattern": req.Pattern, "require_pr": req.RequirePR, "block_force_push": req.BlockForcePush, "block_deletion": req.BlockDeletion})
	writeJSON(w, http.StatusCreated, map[string]any{"id": id})
}

func (h *Handler) handleDeleteProtection(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanAdminRepo(repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid id")
		return
	}
	if err := h.store.DeleteProtection(r.Context(), repo.ID, id); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			writeError(w, http.StatusNotFound, "not found")
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.audit(r, "protection.delete", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name, map[string]any{"id": id})
	w.WriteHeader(http.StatusNoContent)
}

// --- PR review comments (inline diff comments) ---

type reviewDTO struct {
	ID        int64  `json:"id"`
	Author    string `json:"author"`
	File      string `json:"file"`
	Line      int    `json:"line"`
	StartLine int    `json:"start_line,omitempty"`
	Side      string `json:"side"`
	Body      string `json:"body"`
	CreatedAt string `json:"created_at"`
	// Migration 0020 fields. Omitted from JSON when zero so older clients see
	// the same shape they always saw.
	ReviewID   int64  `json:"review_id,omitempty"`
	ResolvedAt string `json:"resolved_at,omitempty"`
	ResolvedBy int64  `json:"resolved_by,omitempty"`
}

func toReviewDTO(c *store.ReviewComment) reviewDTO {
	d := reviewDTO{
		ID: c.ID, Author: c.AuthorName, File: c.File, Line: c.Line, StartLine: c.StartLine,
		Side: c.Side, Body: c.Body,
		CreatedAt:  c.CreatedAt.Format("2006-01-02T15:04:05Z"),
		ReviewID:   c.ReviewID,
		ResolvedBy: c.ResolvedBy,
	}
	if !c.ResolvedAt.IsZero() {
		d.ResolvedAt = c.ResolvedAt.Format("2006-01-02T15:04:05Z")
	}
	return d
}

func (h *Handler) handleListReviewComments(w http.ResponseWriter, r *http.Request) {
	pr, _, ok := h.loadPR(w, r)
	if !ok {
		return
	}
	cs, err := h.store.ListReviewComments(r.Context(), pr.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]reviewDTO, 0, len(cs))
	for _, c := range cs {
		out = append(out, toReviewDTO(c))
	}
	writeJSON(w, http.StatusOK, out)
}

type addReviewReq struct {
	File string `json:"file"`
	Line int    `json:"line"`
	Side string `json:"side"`
	Body string `json:"body"`
}

func (h *Handler) handleAddReviewComment(w http.ResponseWriter, r *http.Request) {
	pr, _, ok := h.loadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	var req addReviewReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	c, err := h.store.AddReviewComment(r.Context(), pr.ID, u.ID, req.File, req.Line, req.Side, req.Body)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	writeJSON(w, http.StatusCreated, toReviewDTO(c))
}

// --- File history + blame + language stats ---

func (h *Handler) handleFileHistory(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	ref := chi.URLParam(r, "ref")
	path := chi.URLParam(r, "*")
	commits, err := h.git.FileHistory(repo.OwnerUsername, repo.Name, ref, path, 100)
	if err != nil {
		if errors.Is(err, gitsvc.ErrNotFound) {
			writeError(w, http.StatusNotFound, "not found")
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, commits)
}

func (h *Handler) handleBlame(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	ref := chi.URLParam(r, "ref")
	path := chi.URLParam(r, "*")
	lines, err := h.git.Blame(repo.OwnerUsername, repo.Name, ref, path)
	if err != nil {
		if errors.Is(err, gitsvc.ErrNotFound) {
			writeError(w, http.StatusNotFound, "not found")
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, lines)
}

func (h *Handler) handleLanguageStats(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	stats, total, err := h.git.LanguageStats(repo.OwnerUsername, repo.Name, repo.DefaultBranch)
	if err != nil {
		// Soft fail: callers (badges, charts) want an empty result, not a 5xx.
		// Previously we wrote `writeError` THEN `writeJSON`, producing two JSON
		// documents concatenated in the body — invalid wire format that broke
		// strict JSON parsers downstream.
		writeJSON(w, http.StatusOK, map[string]any{"languages": map[string]int64{}, "total": 0})
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"languages": stats, "total": total})
}

// --- Stars + Activity ---

func (h *Handler) handleStarStatus(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	uid := int64(0)
	if u != nil {
		uid = u.ID
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"starred": h.store.IsStarred(r.Context(), uid, repo.ID),
		"count":   h.store.StarCount(r.Context(), repo.ID),
	})
}

func (h *Handler) handleStar(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if err := h.store.Star(r.Context(), u.ID, repo.ID); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"starred": true, "count": h.store.StarCount(r.Context(), repo.ID)})
}

func (h *Handler) handleUnstar(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if err := h.store.Unstar(r.Context(), u.ID, repo.ID); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"starred": false, "count": h.store.StarCount(r.Context(), repo.ID)})
}

func (h *Handler) handleRepoActivity(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	acts, err := h.store.ListRepoActivity(r.Context(), repo.ID, limit)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, formatActivities(acts))
}

func (h *Handler) handleUserProfile(w http.ResponseWriter, r *http.Request) {
	username := chi.URLParam(r, "username")
	user, err := h.store.GetUserByUsername(r.Context(), username)
	if err != nil {
		writeError(w, http.StatusNotFound, "user not found")
		return
	}
	repos, _ := h.store.ListReposByOwner(r.Context(), user.ID)
	starred, _ := h.store.ListStarredRepos(r.Context(), user.ID)
	acts, _ := h.store.ListUserActivity(r.Context(), user.ID, 30)
	visibleRepos := []repoDTO{}
	viewer := auth.FromContext(r.Context())
	vid := int64(0)
	visAdmin := false
	if viewer != nil {
		vid = viewer.ID
		visAdmin = viewer.IsAdmin
	}
	for _, rp := range repos {
		if h.store.CanRead(r.Context(), rp, vid, visAdmin) {
			visibleRepos = append(visibleRepos, toRepoDTO(rp))
		}
	}
	visibleStarred := []repoDTO{}
	for _, rp := range starred {
		if h.store.CanRead(r.Context(), rp, vid, visAdmin) {
			visibleStarred = append(visibleStarred, toRepoDTO(rp))
		}
	}
	// Round 26: hide email from anyone but self and admins (privacy).
	publicEmail := ""
	if viewer != nil && (viewer.ID == user.ID || viewer.IsAdmin) {
		publicEmail = user.Email
	}
	writeJSON(w, http.StatusOK, map[string]any{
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
		r, err := h.store.GetRepoByID(context.Background(), id)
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

// formatActivities is the package-level alias kept for callers that don't have a Handler.
// Same behavior but without the repo backfill.
func formatActivities(acts []*store.Activity) []map[string]any {
	out := make([]map[string]any, 0, len(acts))
	for _, a := range acts {
		out = append(out, map[string]any{
			"id":         a.ID,
			"actor":      a.ActorName,
			"kind":       a.Kind,
			"payload":    a.Payload,
			"created_at": a.CreatedAt.Format("2006-01-02T15:04:05Z"),
		})
	}
	return out
}

// --- Archive toggle ---

type archiveReq struct {
	Archived bool `json:"archived"`
}

func (h *Handler) handleArchive(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanAdminRepo(repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "admin only")
		return
	}
	var req archiveReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.store.SetArchived(r.Context(), repo.ID, req.Archived); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out, _ := h.store.GetRepoByID(r.Context(), repo.ID)
	writeJSON(w, http.StatusOK, toRepoDTO(out))
}

// --- Health ---

func (h *Handler) handleHealth(w http.ResponseWriter, r *http.Request) {
	dbErr := h.store.DB().PingContext(r.Context())
	status := "ok"
	if dbErr != nil {
		status = "degraded"
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"status":      status,
		"db":          dbErr == nil,
		"version":     version.Version,
		"go_version":  runtime.Version(),
		"goroutines":  runtime.NumGoroutine(),
		"num_cpu":     runtime.NumCPU(),
		"git_present": gitBinaryPresent(),
	})
}

func gitBinaryPresent() bool {
	_, err := exec.LookPath("git")
	return err == nil
}

// /healthz is the k8s-style "is the process alive" probe. It must NEVER fail
// for transient reasons — only when the process is so broken it should be
// restarted. Returns 200 + "ok" body. Cheap (no DB query).
func (h *Handler) handleLivez(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "text/plain; charset=utf-8")
	w.WriteHeader(http.StatusOK)
	_, _ = w.Write([]byte("ok\n"))
}

// /readyz is "can serve traffic right now" — k8s removes the pod from
// load-balancer when this fails. Checks: DB pings, data dir writable, git CLI present.
// Returns 200 + JSON on success, 503 + JSON on any failure.
func (h *Handler) handleReadyz(w http.ResponseWriter, r *http.Request) {
	checks := map[string]any{}
	ok := true
	if err := h.store.DB().PingContext(r.Context()); err != nil {
		checks["db"] = "fail: " + err.Error()
		ok = false
	} else {
		checks["db"] = "ok"
	}
	if !gitBinaryPresent() {
		checks["git_cli"] = "fail: not in PATH"
		ok = false
	} else {
		checks["git_cli"] = "ok"
	}
	if h.dataDir != "" {
		// Touch a probe file to verify writability.
		probe := filepath.Join(h.dataDir, ".readyz_probe")
		if err := os.WriteFile(probe, []byte{}, 0o600); err != nil {
			checks["data_dir_writable"] = "fail: " + err.Error()
			ok = false
		} else {
			_ = os.Remove(probe)
			checks["data_dir_writable"] = "ok"
		}
	}
	status := http.StatusOK
	if !ok {
		status = http.StatusServiceUnavailable
	}
	writeJSON(w, status, map[string]any{
		"status": ternary(ok, "ready", "not ready"),
		"checks": checks,
	})
}

func ternary(b bool, a, c string) string {
	if b {
		return a
	}
	return c
}

// --- CI controls (cancel + retry + artifacts) ---

func (h *Handler) handleCancelPipeline(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	pid, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid id")
		return
	}
	h.ci.Cancel(pid)
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) handleRetryPipeline(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	pid, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid id")
		return
	}
	newID, err := h.ci.Retry(r.Context(), pid)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"new_pipeline_id": newID})
}

// CI artifact upload (called by jobs from inside a pipeline using FORGED_JOB_TOKEN).
// PUT /api/ci/artifacts/{name}  body=raw bytes
//
//	Headers: Authorization: Bearer <FORGED_JOB_TOKEN>
func (h *Handler) handleCIArtifactUpload(w http.ResponseWriter, r *http.Request) {
	tok := strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer ")
	if tok == "" {
		writeError(w, http.StatusUnauthorized, "missing token")
		return
	}
	jobID := h.ci.VerifyJobToken(tok)
	if jobID == 0 {
		writeError(w, http.StatusUnauthorized, "invalid job token")
		return
	}
	job, err := h.store.GetJob(r.Context(), jobID)
	if err != nil {
		writeError(w, http.StatusNotFound, "job not found")
		return
	}
	name := chi.URLParam(r, "name")
	if name == "" || strings.ContainsAny(name, "/\\") {
		writeError(w, http.StatusBadRequest, "invalid name")
		return
	}
	dir := filepath.Join(h.artifactsDir, strconv.FormatInt(job.PipelineID, 10), strconv.FormatInt(jobID, 10))
	if err := os.MkdirAll(dir, 0o755); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	full := filepath.Join(dir, name)
	f, err := os.Create(full)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	size, copyErr := io.Copy(f, r.Body)
	f.Close()
	if copyErr != nil {
		os.Remove(full)
		writeError(w, http.StatusInternalServerError, copyErr.Error())
		return
	}
	id, err := h.store.AddArtifact(r.Context(), job.PipelineID, jobID, name, full, size)
	if err != nil {
		os.Remove(full)
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusCreated, map[string]any{"id": id, "size": size})
}

func (h *Handler) handleListArtifacts(w http.ResponseWriter, r *http.Request) {
	_, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	pid, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid id")
		return
	}
	arts, err := h.store.ListArtifacts(r.Context(), pid)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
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
	writeJSON(w, http.StatusOK, out)
}

func (h *Handler) handleArtifactDownload(w http.ResponseWriter, r *http.Request) {
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid id")
		return
	}
	a, err := h.store.GetArtifact(r.Context(), id)
	if err != nil {
		writeError(w, http.StatusNotFound, "not found")
		return
	}
	// Permission check: lookup pipeline -> repo -> can read.
	pipe, err := h.store.GetPipeline(r.Context(), a.PipelineID)
	if err != nil {
		writeError(w, http.StatusNotFound, "pipeline missing")
		return
	}
	repo, err := h.store.GetRepoByID(r.Context(), pipe.RepoID)
	if err != nil {
		writeError(w, http.StatusNotFound, "repo missing")
		return
	}
	user := auth.FromContext(r.Context())
	uid := int64(0)
	isAdmin := false
	if user != nil {
		uid = user.ID
		isAdmin = user.IsAdmin
	}
	if !h.store.CanRead(r.Context(), repo, uid, isAdmin) {
		writeError(w, http.StatusForbidden, "forbidden")
		return
	}
	f, err := os.Open(a.StoragePath)
	if err != nil {
		writeError(w, http.StatusInternalServerError, "missing on disk")
		return
	}
	defer f.Close()
	w.Header().Set("Content-Length", strconv.FormatInt(a.SizeBytes, 10))
	w.Header().Set("Content-Disposition", `attachment; filename="`+a.Name+`"`)
	_, _ = io.Copy(w, f)
}

// --- Search ---

func (h *Handler) handleSearch(w http.ResponseWriter, r *http.Request) {
	q := strings.TrimSpace(r.URL.Query().Get("q"))
	if q == "" {
		writeJSON(w, http.StatusOK, []any{})
		return
	}
	user := auth.FromContext(r.Context())
	uid := int64(0)
	isAdmin := false
	if user != nil {
		uid = user.ID
		isAdmin = user.IsAdmin
	}
	results, err := h.store.SearchFiles(r.Context(), q, uid, isAdmin, 50)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, results)
}
