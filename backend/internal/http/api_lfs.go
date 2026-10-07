package http

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strings"

	"github.com/fengwenxuan/forged/internal/store"
	"github.com/go-chi/chi/v5"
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

func (h *Handler) handleLFSBatch(w http.ResponseWriter, r *http.Request) {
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

	publicBase := h.publicBaseURL(r)
	// Forward the caller's Authorization header so git-lfs can re-use it on
	// the follow-up PUT/GET — no separate token issuance needed.
	authHeader := r.Header.Get("Authorization")

	out := lfsBatchResp{Transfer: "basic"}
	for _, obj := range req.Objects {
		entry := lfsObjectRespOut{OID: obj.OID, Size: obj.Size}
		if len(obj.OID) != 64 {
			entry.Error = &lfsActionError{Code: 422, Message: "invalid oid"}
			out.Objects = append(out.Objects, entry)
			continue
		}
		switch req.Operation {
		case "upload":
			// If we already have this object, no upload needed — return no
			// actions so git-lfs treats it as already-stored. This is the
			// dedup win across forks + branches.
			existing, _ := h.store.LookupLFSObject(r.Context(), repo.ID, obj.OID)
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
			existing, _ := h.store.LookupLFSObject(r.Context(), repo.ID, obj.OID)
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

// handleLFSUpload streams body → temp file → atomic rename to the content-
// addressed path. Verifies SHA-256 inline; mismatched bytes return 422 and
// the temp file is deleted.
//
// Max object size: 5 GiB per blob (same cap as the CI cache). LFS clients
// chunk transfers internally so this is per-request, not per-overall-push.
const maxLFSObjectBytes = 5 << 30

func (h *Handler) handleLFSUpload(w http.ResponseWriter, r *http.Request) {
	_, repo, ok := h.authorizeGit(w, r, true)
	if !ok {
		return
	}
	oid := chi.URLParam(r, "oid")
	if len(oid) != 64 {
		http.Error(w, "invalid oid", http.StatusBadRequest)
		return
	}

	dir := filepath.Join(h.dataDir, "lfs", fmt.Sprintf("%d", repo.ID), oid[:2])
	if err := os.MkdirAll(dir, 0o755); err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	final := filepath.Join(dir, oid)
	tmp := final + ".tmp"

	f, err := os.Create(tmp)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	r.Body = http.MaxBytesReader(w, r.Body, maxLFSObjectBytes)

	hasher := sha256.New()
	n, copyErr := io.Copy(io.MultiWriter(f, hasher), r.Body)
	if cerr := f.Close(); copyErr == nil {
		copyErr = cerr
	}
	if copyErr != nil {
		_ = os.Remove(tmp)
		http.Error(w, copyErr.Error(), http.StatusBadRequest)
		return
	}
	got := hex.EncodeToString(hasher.Sum(nil))
	if !strings.EqualFold(got, oid) {
		_ = os.Remove(tmp)
		http.Error(w, "oid mismatch: client claimed "+oid+", computed "+got, http.StatusUnprocessableEntity)
		return
	}
	if err := os.Rename(tmp, final); err != nil {
		_ = os.Remove(tmp)
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}

	relPath := filepath.Join("lfs", fmt.Sprintf("%d", repo.ID), oid[:2], oid)
	if _, err := h.store.PutLFSObject(r.Context(), repo.ID, oid, n, relPath); err != nil {
		// Object is on disk but DB row failed — best to leave the file and
		// surface the error. A retry will succeed on the upsert path.
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	w.WriteHeader(http.StatusOK)
}

func (h *Handler) handleLFSDownload(w http.ResponseWriter, r *http.Request) {
	_, repo, ok := h.authorizeGit(w, r, false)
	if !ok {
		return
	}
	oid := chi.URLParam(r, "oid")
	if len(oid) != 64 {
		http.Error(w, "invalid oid", http.StatusBadRequest)
		return
	}
	obj, err := h.store.LookupLFSObject(r.Context(), repo.ID, oid)
	if err != nil || obj == nil {
		http.Error(w, "object not found", http.StatusNotFound)
		return
	}
	full := filepath.Join(h.dataDir, obj.BlobPath)
	f, err := os.Open(full)
	if err != nil {
		http.Error(w, "object missing on disk", http.StatusInternalServerError)
		return
	}
	defer f.Close()
	w.Header().Set("Content-Type", "application/octet-stream")
	w.Header().Set("Content-Length", fmt.Sprintf("%d", obj.Size))
	w.Header().Set("ETag", `"`+oid+`"`)
	w.Header().Set("Cache-Control", "private, max-age=31536000, immutable")
	if _, err := io.Copy(w, f); err == nil {
		h.store.TouchLFSObject(r.Context(), repo.ID, oid)
	}
}

// Compile-time guard that store.LFSObject is the right shape.
var _ = store.LFSObject{}
