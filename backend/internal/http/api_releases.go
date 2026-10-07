package http

import (
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- tags ---

func (h *Handler) handleListTags(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	tags, err := h.git.Tags(repo.OwnerUsername, repo.Name)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if tags == nil {
		tags = []gitsvc.Tag{}
	}
	writeJSON(w, http.StatusOK, tags)
}

// --- releases ---

type releaseDTO struct {
	ID           int64      `json:"id"`
	Tag          string     `json:"tag"`
	Name         string     `json:"name"`
	Body         string     `json:"body"`
	IsDraft      bool       `json:"is_draft"`
	IsPrerelease bool       `json:"is_prerelease"`
	Author       string     `json:"author"`
	CreatedAt    string     `json:"created_at"`
	UpdatedAt    string     `json:"updated_at"`
	Assets       []assetDTO `json:"assets,omitempty"`
}

type assetDTO struct {
	ID            int64  `json:"id"`
	Name          string `json:"name"`
	Size          int64  `json:"size"`
	ContentType   string `json:"content_type"`
	DownloadCount int64  `json:"download_count"`
	URL           string `json:"url"`
	CreatedAt     string `json:"created_at"`
}

func (h *Handler) handleListReleases(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	rs, err := h.store.ListReleases(r.Context(), repo.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]releaseDTO, 0, len(rs))
	for _, rel := range rs {
		dto := toReleaseDTO(rel)
		assets, _ := h.store.ListReleaseAssets(r.Context(), rel.ID)
		dto.Assets = toAssetDTOs(repo.OwnerUsername, repo.Name, rel.Tag, assets)
		out = append(out, dto)
	}
	writeJSON(w, http.StatusOK, out)
}

type createReleaseReq struct {
	Tag          string `json:"tag"`
	Name         string `json:"name"`
	Body         string `json:"body"`
	IsDraft      bool   `json:"is_draft"`
	IsPrerelease bool   `json:"is_prerelease"`
}

func (h *Handler) handleCreateRelease(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	var req createReleaseReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	rel, err := h.store.CreateRelease(r.Context(), repo.ID, u.ID, req.Tag, req.Name, req.Body, req.IsDraft, req.IsPrerelease)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	h.store.RecordActivity(r.Context(), repo.ID, u.ID, "release.created", map[string]any{"tag": rel.Tag})
	writeJSON(w, http.StatusCreated, toReleaseDTO(rel))
}

func (h *Handler) handleGetRelease(w http.ResponseWriter, r *http.Request) {
	rel, _, ok := h.loadRelease(w, r)
	if !ok {
		return
	}
	dto := toReleaseDTO(rel)
	assets, _ := h.store.ListReleaseAssets(r.Context(), rel.ID)
	repo, _ := h.store.GetRepoByID(r.Context(), rel.RepoID)
	if repo != nil {
		dto.Assets = toAssetDTOs(repo.OwnerUsername, repo.Name, rel.Tag, assets)
	}
	writeJSON(w, http.StatusOK, dto)
}

type updateReleaseReq struct {
	Name         string `json:"name"`
	Body         string `json:"body"`
	IsDraft      bool   `json:"is_draft"`
	IsPrerelease bool   `json:"is_prerelease"`
}

func (h *Handler) handleUpdateRelease(w http.ResponseWriter, r *http.Request) {
	rel, repo, ok := h.loadRelease(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	var req updateReleaseReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.store.UpdateRelease(r.Context(), rel.ID, req.Name, req.Body, req.IsDraft, req.IsPrerelease); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out, _ := h.store.GetReleaseByID(r.Context(), rel.ID)
	writeJSON(w, http.StatusOK, toReleaseDTO(out))
}

func (h *Handler) handleDeleteRelease(w http.ResponseWriter, r *http.Request) {
	rel, repo, ok := h.loadRelease(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanAdminRepo(repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "admin only")
		return
	}
	if err := h.store.DeleteRelease(r.Context(), repo.ID, rel.ID); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

// PUT /api/repos/{owner}/{name}/releases/{tag}/assets/{filename}
// raw body = file content
func (h *Handler) handleUploadAsset(w http.ResponseWriter, r *http.Request) {
	rel, repo, ok := h.loadRelease(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	filename := chi.URLParam(r, "filename")
	if filename == "" || strings.ContainsAny(filename, "/\\") {
		writeError(w, http.StatusBadRequest, "invalid filename")
		return
	}
	contentType := r.Header.Get("Content-Type")
	if contentType == "" {
		contentType = "application/octet-stream"
	}

	// Persist to <data>/release-assets/<release_id>/<random>-<filename>
	dir := filepath.Join(h.assetsDir, strconv.FormatInt(rel.ID, 10))
	if err := os.MkdirAll(dir, 0o755); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	suffix := make([]byte, 6)
	_, _ = rand.Read(suffix)
	full := filepath.Join(dir, hex.EncodeToString(suffix)+"-"+filename)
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
	id, err := h.store.AddReleaseAsset(r.Context(), rel.ID, filename, contentType, full, size)
	if err != nil {
		os.Remove(full)
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusCreated, map[string]any{"id": id, "size": size})
}

// GET /<owner>/<name>/releases/{tag}/{filename} → asset download (public-ish; respects repo perms)
func (h *Handler) handleDownloadAsset(w http.ResponseWriter, r *http.Request) {
	owner := chi.URLParam(r, "owner")
	name := chi.URLParam(r, "name")
	tag := chi.URLParam(r, "tag")
	filename := chi.URLParam(r, "filename")

	repo, err := h.store.GetRepo(r.Context(), owner, name)
	if err != nil || h.store.IsRepoDeleted(r.Context(), repo.ID) {
		http.Error(w, "repo not found", http.StatusNotFound)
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
		http.Error(w, "forbidden", http.StatusForbidden)
		return
	}
	rel, err := h.store.GetReleaseByTag(r.Context(), repo.ID, tag)
	if err != nil {
		http.Error(w, "release not found", http.StatusNotFound)
		return
	}
	assets, _ := h.store.ListReleaseAssets(r.Context(), rel.ID)
	for _, a := range assets {
		if a.Name == filename {
			f, err := os.Open(a.StoragePath)
			if err != nil {
				http.Error(w, "asset missing on disk", http.StatusInternalServerError)
				return
			}
			defer f.Close()
			h.store.IncrementAssetDownload(r.Context(), a.ID)
			w.Header().Set("Content-Type", a.ContentType)
			w.Header().Set("Content-Length", strconv.FormatInt(a.SizeBytes, 10))
			w.Header().Set("Content-Disposition", `attachment; filename="`+a.Name+`"`)
			_, _ = io.Copy(w, f)
			return
		}
	}
	http.Error(w, "asset not found", http.StatusNotFound)
}

func (h *Handler) loadRelease(w http.ResponseWriter, r *http.Request) (*store.Release, *store.Repo, bool) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return nil, nil, false
	}
	tag := chi.URLParam(r, "tag")
	if tag == "" {
		writeError(w, http.StatusBadRequest, "tag required")
		return nil, nil, false
	}
	rel, err := h.store.GetReleaseByTag(r.Context(), repo.ID, tag)
	if err != nil {
		if errors.Is(err, store.ErrNotFound) {
			writeError(w, http.StatusNotFound, "release not found")
			return nil, nil, false
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return nil, nil, false
	}
	return rel, repo, true
}

func toReleaseDTO(r *store.Release) releaseDTO {
	return releaseDTO{
		ID:           r.ID,
		Tag:          r.Tag,
		Name:         r.Name,
		Body:         r.Body,
		IsDraft:      r.IsDraft,
		IsPrerelease: r.IsPrerelease,
		Author:       r.AuthorName,
		CreatedAt:    r.CreatedAt.Format("2006-01-02T15:04:05Z"),
		UpdatedAt:    r.UpdatedAt.Format("2006-01-02T15:04:05Z"),
	}
}

func toAssetDTOs(owner, name, tag string, assets []*store.ReleaseAsset) []assetDTO {
	out := make([]assetDTO, 0, len(assets))
	for _, a := range assets {
		out = append(out, assetDTO{
			ID:            a.ID,
			Name:          a.Name,
			Size:          a.SizeBytes,
			ContentType:   a.ContentType,
			DownloadCount: a.DownloadCount,
			URL:           fmt.Sprintf("/%s/%s/releases/download/%s/%s", owner, name, tag, a.Name),
			CreatedAt:     a.CreatedAt.Format("2006-01-02T15:04:05Z"),
		})
	}
	return out
}
