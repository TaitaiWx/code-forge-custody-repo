package githttp

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"os"
	"path/filepath"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/objectstore"
	"github.com/fengwenxuan/forged/internal/store"
)

// Minimal Git LFS server. Speaks the "basic" transfer protocol — the one
// `git lfs` uses by default and the one every client implementation honors.
//
// Routes (mounted on the .git smart-http surface):
//
//   POST /<owner>/<name>.git/info/lfs/objects/batch
//     body: {"operation":"download"|"upload","objects":[{"oid":"sha256...","size":N}, ...]}
//     resp: {"transfer":"basic","objects":[{oid,size,actions:{upload|download:{href,header}}}, ...]}
//
//   PUT  /<owner>/<name>.git/info/lfs/objects/<oid>     (upload, body = raw bytes)
//   GET  /<owner>/<name>.git/info/lfs/objects/<oid>     (download)
//
// Auth: same Basic-auth flow as smart-http git (h.authorizeGit). All three
// endpoints check repo read for download, repo write for upload. The Batch
// API response embeds the same Authorization header back into each object's
// `header.Authorization` so git-lfs reuses it for the follow-up PUT/GET.

const lfsContentType = "application/vnd.git-lfs+json"

type lfsBatchReq struct {
	Operation string         `json:"operation"`
	Transfers []string       `json:"transfers"`
	Ref       map[string]any `json:"ref"`
	Objects   []lfsObjectReq `json:"objects"`
}

type lfsObjectReq struct {
	OID  string `json:"oid"`
	Size int64  `json:"size"`
}

type lfsBatchResp struct {
	Transfer string             `json:"transfer"`
	Objects  []lfsObjectRespOut `json:"objects"`
}

type lfsObjectRespOut struct {
	OID     string                       `json:"oid"`
	Size    int64                        `json:"size"`
	Actions map[string]lfsActionResponse `json:"actions,omitempty"`
	Error   *lfsActionError              `json:"error,omitempty"`
}

type lfsActionResponse struct {
	HRef   string            `json:"href"`
	Header map[string]string `json:"header,omitempty"`
}

type lfsActionError struct {
	Code    int    `json:"code"`
	Message string `json:"message"`
}

func (h *Handler) LFSBatch(w http.ResponseWriter, r *http.Request) {
	var req lfsBatchReq
	if err := json.NewDecoder(io.LimitReader(r.Body, 1<<20)).Decode(&req); err != nil {
		http.Error(w, "invalid json", http.StatusBadRequest)
		return
	}
	requireWrite := req.Operation == "upload"
	_, repo, ok := h.authorizeGit(w, r, requireWrite)
	if !ok {
		return
	}
	if requireWrite && repo.IsArchived {
		http.Error(w, "repo is archived", http.StatusForbidden)
		return
	}

	publicBase := h.PublicBaseURL(r)
	// Forward the caller's Authorization header so git-lfs can re-use it on
	// the follow-up PUT/GET — no separate token issuance needed.
	authHeader := r.Header.Get("Authorization")

	out := lfsBatchResp{Transfer: "basic", Objects: make([]lfsObjectRespOut, 0, len(req.Objects))}
	for _, obj := range req.Objects {
		entry := lfsObjectRespOut{OID: obj.OID, Size: obj.Size}
		if _, err := store.LFSObjectKey(repo.ID, obj.OID); err != nil {
			entry.Error = &lfsActionError{Code: 422, Message: "invalid oid"}
			out.Objects = append(out.Objects, entry)
			continue
		}
		existing, err := h.Store.LookupLFSObject(r.Context(), repo.ID, obj.OID)
		if err != nil || (existing != nil && strings.HasPrefix(existing.BlobPath, objectstore.RemotePrefix) && h.ObjectStorage == nil) {
			entry.Error = &lfsActionError{Code: 503, Message: "object storage unavailable"}
			out.Objects = append(out.Objects, entry)
			continue
		}
		switch req.Operation {
		case "upload":
			// If we already have this object, no upload needed — return no
			// actions so git-lfs treats it as already-stored. This is the
			// dedup win across forks + branches.
			if existing != nil && existing.Size == obj.Size {
				out.Objects = append(out.Objects, entry)
				continue
			}
			entry.Actions = map[string]lfsActionResponse{
				"upload": {
					HRef:   fmt.Sprintf("%s/%s/%s.git/info/lfs/objects/%s", publicBase, repo.OwnerUsername, repo.Name, obj.OID),
					Header: map[string]string{"Authorization": authHeader},
				},
			}
		case "download":
			if existing == nil {
				entry.Error = &lfsActionError{Code: 404, Message: "object not found"}
				break
			}
			entry.Actions = map[string]lfsActionResponse{
				"download": {
					HRef:   fmt.Sprintf("%s/%s/%s.git/info/lfs/objects/%s", publicBase, repo.OwnerUsername, repo.Name, obj.OID),
					Header: map[string]string{"Authorization": authHeader},
				},
			}
		default:
			entry.Error = &lfsActionError{Code: 400, Message: "unknown operation"}
		}
		out.Objects = append(out.Objects, entry)
	}

	w.Header().Set("Content-Type", lfsContentType)
	_ = json.NewEncoder(w).Encode(out)
}

// Each LFS upload request contains one object, up to 5 GiB.
const maxLFSObjectBytes = 5 << 30

// LFSUpload verifies the SHA-256 before publishing the object and recording metadata.
func (h *Handler) LFSUpload(w http.ResponseWriter, r *http.Request) {
	_, repo, ok := h.authorizeGit(w, r, true)
	if !ok {
		return
	}
	if repo.IsArchived {
		http.Error(w, "repo is archived", http.StatusForbidden)
		return
	}
	oid := chi.URLParam(r, "oid")
	key, err := store.LFSObjectKey(repo.ID, oid)
	if err != nil {
		http.Error(w, "invalid oid", http.StatusBadRequest)
		return
	}

	final := filepath.Join(h.DataDir, filepath.FromSlash(key))
	var stagingDir string
	if h.ObjectStorage == nil {
		// A local instance can read old rows, but must not replace a remote
		// object or change its location after disabling the shared backend.
		existing, err := h.Store.LookupLFSObject(r.Context(), repo.ID, oid)
		if err != nil || (existing != nil && strings.HasPrefix(existing.BlobPath, objectstore.RemotePrefix)) {
			http.Error(w, "object storage unavailable", http.StatusServiceUnavailable)
			return
		}
		stagingDir = filepath.Dir(final)
		if err := os.MkdirAll(stagingDir, 0o755); err != nil {
			http.Error(w, "could not prepare object storage", http.StatusInternalServerError)
			return
		}
	}
	f, err := os.CreateTemp(stagingDir, ".forged-lfs-*")
	if err != nil {
		http.Error(w, "could not stage LFS upload", http.StatusInternalServerError)
		return
	}
	defer os.Remove(f.Name())
	defer f.Close()
	r.Body = http.MaxBytesReader(w, r.Body, maxLFSObjectBytes)

	hasher := sha256.New()
	n, copyErr := io.Copy(io.MultiWriter(f, hasher), r.Body)
	if copyErr != nil {
		var limit *http.MaxBytesError
		if errors.As(copyErr, &limit) {
			http.Error(w, "LFS object exceeds 5 GiB", http.StatusRequestEntityTooLarge)
		} else {
			http.Error(w, "could not stage LFS upload", http.StatusBadRequest)
		}
		return
	}
	got := hex.EncodeToString(hasher.Sum(nil))
	if !strings.EqualFold(got, oid) {
		http.Error(w, "oid mismatch: client claimed "+oid+", computed "+got, http.StatusUnprocessableEntity)
		return
	}
	ctx, release, err := h.Store.ReserveStorage(r.Context(), repo.ID, n, oid)
	if err != nil {
		if !httpx.WriteStorageError(w, err) {
			http.Error(w, "could not reserve LFS storage", http.StatusServiceUnavailable)
		}
		return
	}
	defer release()
	location := key
	if h.ObjectStorage != nil {
		if _, err := f.Seek(0, io.SeekStart); err != nil {
			http.Error(w, "could not read staged LFS object", http.StatusInternalServerError)
			return
		}
		if err := h.ObjectStorage.Put(r.Context(), key, f, n); err != nil {
			slog.Warn("shared LFS upload failed", "repo_id", repo.ID, "error", err)
			http.Error(w, "could not store LFS object", http.StatusServiceUnavailable)
			return
		}
		location = objectstore.RemotePrefix + key
	} else if err := publishLocalLFS(f, final); err != nil {
		http.Error(w, "could not store LFS object locally", http.StatusInternalServerError)
		return
	}
	if _, err := h.Store.PutLFSObject(ctx, repo.ID, oid, n, location); err != nil {
		if !httpx.WriteStorageError(w, err) {
			http.Error(w, "could not record LFS object", http.StatusInternalServerError)
		}
		return
	}
	w.WriteHeader(http.StatusOK)
}

func publishLocalLFS(file *os.File, final string) error {
	if err := file.Sync(); err != nil {
		return err
	}
	if err := file.Close(); err != nil {
		return err
	}
	return os.Rename(file.Name(), final)
}

func (h *Handler) LFSDownload(w http.ResponseWriter, r *http.Request) {
	_, repo, ok := h.authorizeGit(w, r, false)
	if !ok {
		return
	}
	oid := chi.URLParam(r, "oid")
	key, err := store.LFSObjectKey(repo.ID, oid)
	if err != nil {
		http.Error(w, "invalid oid", http.StatusBadRequest)
		return
	}
	obj, err := h.Store.LookupLFSObject(r.Context(), repo.ID, oid)
	if err != nil {
		http.Error(w, "could not load LFS object", http.StatusServiceUnavailable)
		return
	}
	if obj == nil {
		http.Error(w, "object not found", http.StatusNotFound)
		return
	}
	f, size, err := objectstore.Open(r.Context(), h.ObjectStorage, obj.BlobPath, key, h.DataDir, key)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			http.Error(w, "LFS object not found", http.StatusNotFound)
		} else {
			slog.Warn("LFS object could not be opened", "repo_id", repo.ID, "error", err)
			http.Error(w, "object storage unavailable", http.StatusServiceUnavailable)
		}
		return
	}
	defer f.Close()
	if size != obj.Size {
		http.Error(w, "LFS object size mismatch", http.StatusInternalServerError)
		return
	}
	w.Header().Set("Content-Type", "application/octet-stream")
	w.Header().Set("Content-Length", fmt.Sprintf("%d", obj.Size))
	w.Header().Set("ETag", `"`+oid+`"`)
	w.Header().Set("Cache-Control", "private, max-age=31536000, immutable")
	if n, err := io.Copy(w, f); err == nil && n == size {
		h.Store.TouchLFSObject(r.Context(), repo.ID, oid)
	}
}
