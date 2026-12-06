package repo

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"mime"
	"net/http"
	"net/url"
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

func (h *Handler) ListReleases(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	rs, err := h.Store.ListReleases(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]releaseDTO, 0, len(rs))
	for _, rel := range rs {
		dto := toReleaseDTO(rel)
		assets, _ := h.Store.ListReleaseAssets(r.Context(), rel.ID)
		dto.Assets = toAssetDTOs(repo.OwnerUsername, repo.Name, rel.Tag, assets)
		out = append(out, dto)
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type createReleaseReq struct {
	Tag          string `json:"tag"`
	Name         string `json:"name"`
	Body         string `json:"body"`
	IsDraft      bool   `json:"is_draft"`
	IsPrerelease bool   `json:"is_prerelease"`
}

func (h *Handler) CreateRelease(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	var req createReleaseReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if _, ok := h.CheckTagCreationAccess(w, r, repo, req.Tag); !ok {
		return
	}
	rel, err := h.Store.CreateRelease(r.Context(), repo.ID, u.ID, req.Tag, req.Name, req.Body, req.IsDraft, req.IsPrerelease)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	h.Store.RecordActivity(r.Context(), repo.ID, u.ID, "release.created", map[string]any{"tag": rel.Tag})
	httpx.WriteJSON(w, http.StatusCreated, toReleaseDTO(rel))
}

func (h *Handler) GetRelease(w http.ResponseWriter, r *http.Request) {
	rel, _, ok := h.loadRelease(w, r)
	if !ok {
		return
	}
	dto := toReleaseDTO(rel)
	assets, _ := h.Store.ListReleaseAssets(r.Context(), rel.ID)
	repo, _ := h.Store.GetRepoByID(r.Context(), rel.RepoID)
	if repo != nil {
		dto.Assets = toAssetDTOs(repo.OwnerUsername, repo.Name, rel.Tag, assets)
	}
	httpx.WriteJSON(w, http.StatusOK, dto)
}

type updateReleaseReq struct {
	Name         string `json:"name"`
	Body         string `json:"body"`
	IsDraft      bool   `json:"is_draft"`
	IsPrerelease bool   `json:"is_prerelease"`
}

func (h *Handler) UpdateRelease(w http.ResponseWriter, r *http.Request) {
	rel, repo, ok := h.loadRelease(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	if _, ok := h.CheckTagCreationAccess(w, r, repo, rel.Tag); !ok {
		return
	}
	var req updateReleaseReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.Store.UpdateRelease(r.Context(), rel.ID, req.Name, req.Body, req.IsDraft, req.IsPrerelease); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out, _ := h.Store.GetReleaseByID(r.Context(), rel.ID)
	httpx.WriteJSON(w, http.StatusOK, toReleaseDTO(out))
}

func (h *Handler) DeleteRelease(w http.ResponseWriter, r *http.Request) {
	rel, repo, ok := h.loadRelease(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepoCtx(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "admin only")
		return
	}
	if _, ok := h.CheckTagCreationAccess(w, r, repo, rel.Tag); !ok {
		return
	}
	if err := h.Store.DeleteRelease(r.Context(), repo.ID, rel.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

// PUT /api/repos/{owner}/{name}/releases/{tag}/assets/{filename}
// raw body = file content
func (h *Handler) UploadAsset(w http.ResponseWriter, r *http.Request) {
	rel, repo, ok := h.loadRelease(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	if _, ok := h.CheckTagCreationAccess(w, r, repo, rel.Tag); !ok {
		return
	}
	filename := decodedRouteParam(r, "filename")
	if filename == "" || strings.ContainsAny(filename, "/\\\x00\r\n") {
		httpx.WriteError(w, http.StatusBadRequest, "invalid filename")
		return
	}
	contentType := r.Header.Get("Content-Type")
	if contentType == "" {
		contentType = "application/octet-stream"
	}

	var dir string
	if h.ObjectStorage == nil {
		dir = filepath.Join(h.AssetsDir, strconv.FormatInt(rel.ID, 10))
		if err := os.MkdirAll(dir, 0o755); err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, "could not prepare release storage")
			return
		}
	}
	f, err := os.CreateTemp(dir, "asset-")
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not stage release asset")
		return
	}
	keepLocal := false
	defer func() {
		_ = f.Close()
		if !keepLocal {
			_ = os.Remove(f.Name())
		}
	}()
	size, err := io.Copy(f, r.Body)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not write release asset")
		return
	}
	ctx, finish, err := h.Store.ReserveStorage(r.Context(), repo.ID, size, "")
	if err != nil {
		if !httpx.WriteStorageError(w, err) {
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not reserve release storage")
		}
		return
	}
	defer finish()
	key, err := store.ReleaseAssetKey(rel.ID, f.Name())
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "invalid release asset location")
		return
	}
	var sharedKey string
	if h.ObjectStorage == nil {
		if err := errors.Join(f.Sync(), f.Close()); err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, "could not save release asset")
			return
		}
		// Keep a published payload if the database commit outcome is uncertain.
		keepLocal = true
	} else {
		if _, err := f.Seek(0, io.SeekStart); err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, "could not read staged release asset")
			return
		}
		sharedKey = store.ReleaseAssetObjectPrefix + key
		if err := h.ObjectStorage.Put(r.Context(), sharedKey, f, size); err != nil {
			slog.Warn("shared release asset upload failed", "release_id", rel.ID, "err", err)
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not store release asset")
			return
		}
		key = objectstore.RemotePrefix + sharedKey
	}
	id, err := h.Store.AddReleaseAsset(ctx, rel.ID, filename, contentType, key, size)
	if err != nil {
		if httpx.WriteStorageError(w, err) {
			keepLocal = false
			if sharedKey != "" {
				cleanup, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
				defer cancel()
				_ = h.ObjectStorage.Delete(cleanup, sharedKey)
			}
			return
		}
		slog.Warn("record release asset failed", "release_id", rel.ID, "err", err)
		httpx.WriteError(w, http.StatusInternalServerError, "could not record release asset")
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id, "size": size})
}

// GET /<owner>/<name>/releases/{tag}/{filename} → asset download (public-ish; respects repo perms)
func (h *Handler) DownloadAsset(w http.ResponseWriter, r *http.Request) {
	owner := chi.URLParam(r, "owner")
	name := chi.URLParam(r, "name")
	tag := decodedRouteParam(r, "tag")
	filename := decodedRouteParam(r, "filename")

	repo, err := h.Store.GetRepo(r.Context(), owner, name)
	if err != nil || h.Store.IsRepoDeleted(r.Context(), repo.ID) {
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
	if !h.Store.CanRead(r.Context(), repo, uid, isAdmin) {
		http.Error(w, "forbidden", http.StatusForbidden)
		return
	}
	rel, err := h.Store.GetReleaseByTag(r.Context(), repo.ID, tag)
	if err != nil {
		http.Error(w, "release not found", http.StatusNotFound)
		return
	}
	assets, _ := h.Store.ListReleaseAssets(r.Context(), rel.ID)
	for _, a := range assets {
		if a.Name == filename {
			h.sendReleaseAsset(w, r, a)
			return
		}
	}
	http.Error(w, "asset not found", http.StatusNotFound)
}

func (h *Handler) sendReleaseAsset(w http.ResponseWriter, r *http.Request, a *store.ReleaseAsset) {
	key, err := store.ReleaseAssetKey(a.ReleaseID, a.StoragePath)
	if err != nil {
		http.Error(w, "invalid release asset location", http.StatusInternalServerError)
		return
	}
	f, size, err := objectstore.Open(r.Context(), h.ObjectStorage, a.StoragePath, store.ReleaseAssetObjectPrefix+key, h.AssetsDir, key)
	if errors.Is(err, os.ErrNotExist) {
		http.Error(w, "asset not found", http.StatusNotFound)
		return
	}
	if err != nil {
		slog.Warn("open release asset failed", "asset_id", a.ID, "err", err)
		http.Error(w, "release storage unavailable", http.StatusServiceUnavailable)
		return
	}
	defer f.Close()
	if size != a.SizeBytes {
		http.Error(w, "asset size mismatch", http.StatusInternalServerError)
		return
	}
	w.Header().Set("Content-Type", a.ContentType)
	w.Header().Set("Content-Length", strconv.FormatInt(size, 10))
	w.Header().Set("Content-Disposition", mime.FormatMediaType("attachment", map[string]string{"filename": a.Name}))
	if n, err := io.Copy(w, f); err == nil && n == size {
		h.Store.IncrementAssetDownload(r.Context(), a.ID)
	}
}

func (h *Handler) loadRelease(w http.ResponseWriter, r *http.Request) (*store.Release, *store.Repo, bool) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return nil, nil, false
	}
	tag := decodedRouteParam(r, "tag")
	if tag == "" {
		httpx.WriteError(w, http.StatusBadRequest, "tag required")
		return nil, nil, false
	}
	rel, err := h.Store.GetReleaseByTag(r.Context(), repo.ID, tag)
	if err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "release not found")
			return nil, nil, false
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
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
			URL:           fmt.Sprintf("/%s/%s/releases/download/%s/%s", owner, name, url.PathEscape(tag), url.PathEscape(a.Name)),
			CreatedAt:     a.CreatedAt.Format("2006-01-02T15:04:05Z"),
		})
	}
	return out
}
