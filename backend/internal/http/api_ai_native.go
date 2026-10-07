package http

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"log/slog"
	"net/http"
	"path/filepath"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// AI-native handlers added in migration 0022:
//
//   POST /api/repos/{owner}/{name}/ai/commit-msg-from-diff
//        body: {base, head}                — server computes the diff for you
//        resp: {message, model}
//
//   POST /api/repos/{owner}/{name}/search/semantic
//        body: {query, top_k?}             — embedding-based code search
//        resp: {hits: [{file, score, snippet, sha256}], indexed_count, model}
//
//   POST /api/repos/{owner}/{name}/ai/reindex
//        Triggers a background indexing pass for the repo. Synchronous reply
//        gives an estimate; the actual work happens in a goroutine.
//
//   GET  /api/repos/{owner}/{name}/pipelines/{id}/diagnoses
//        resp: [{id, body, model, created_at, job_id}]
//
// All four gracefully no-op when the AI provider has no API key (returning
// 503 with a clear message, not 500).

// ---- C2: commit-msg-from-diff -----------------------------------------------

type commitMsgFromDiffReq struct {
	Base string `json:"base"`
	Head string `json:"head"`
}

func (h *Handler) handleAICommitMessageFromDiff(w http.ResponseWriter, r *http.Request) {
	if !h.AI.Enabled() {
		httpx.WriteError(w, http.StatusServiceUnavailable, "AI disabled (set FORGED_AI_API_KEY)")
		return
	}
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanRead(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "read access required")
		return
	}
	var req commitMsgFromDiffReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	req.Base = strings.TrimSpace(req.Base)
	req.Head = strings.TrimSpace(req.Head)
	if req.Base == "" || req.Head == "" {
		httpx.WriteError(w, http.StatusBadRequest, "base and head required")
		return
	}

	cd, err := h.Git.Compare(repo.OwnerUsername, repo.Name, req.Base, req.Head)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	var diff strings.Builder
	for _, f := range cd.Files {
		diff.WriteString("diff --git a/" + f.From + " b/" + f.To + "\n")
		diff.WriteString(f.Patch)
		diff.WriteString("\n")
	}
	if diff.Len() == 0 {
		httpx.WriteError(w, http.StatusBadRequest, "no diff between base and head")
		return
	}
	msg, err := h.AI.SuggestCommitMessage(r.Context(), diff.String())
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"message": msg,
		"model":   h.AI.Model(),
	})
}

// ---- C4: semantic search ----------------------------------------------------

type semanticSearchReq struct {
	Query string `json:"query"`
	TopK  int    `json:"top_k"`
}

func (h *Handler) handleSemanticSearch(w http.ResponseWriter, r *http.Request) {
	if !h.AI.Enabled() {
		httpx.WriteError(w, http.StatusServiceUnavailable, "AI disabled (set FORGED_AI_API_KEY)")
		return
	}
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanRead(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "read access required")
		return
	}
	var req semanticSearchReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if strings.TrimSpace(req.Query) == "" {
		httpx.WriteError(w, http.StatusBadRequest, "query required")
		return
	}
	if req.TopK <= 0 {
		req.TopK = 10
	}

	indexed, _ := h.Store.CountEmbeddings(r.Context(), repo.ID)
	if indexed == 0 {
		httpx.WriteJSON(w, http.StatusOK, map[string]any{
			"hits":          []any{},
			"indexed_count": 0,
			"hint":          "no files indexed yet — POST /api/repos/{owner}/{name}/ai/reindex to build the index",
		})
		return
	}

	vecs, err := h.AI.Embed(r.Context(), []string{req.Query})
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "embed query: "+err.Error())
		return
	}
	if len(vecs) == 0 {
		httpx.WriteError(w, http.StatusInternalServerError, "empty embedding response")
		return
	}

	hits, err := h.Store.SearchSimilar(r.Context(), repo.ID, vecs[0], req.TopK)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}

	out := make([]map[string]any, 0, len(hits))
	for _, hit := range hits {
		out = append(out, map[string]any{
			"file":    hit.FilePath,
			"score":   hit.Score,
			"sha256":  hit.SHA256,
			"snippet": hit.Snippet,
		})
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"hits":          out,
		"indexed_count": indexed,
		"model":         h.AI.EmbeddingModel(),
	})
}

// handleReindex triggers a background indexing pass. Async because indexing
// can take many seconds; the API returns immediately so the user isn't stuck
// waiting on a long-running request.
func (h *Handler) handleReindex(w http.ResponseWriter, r *http.Request) {
	if !h.AI.Enabled() {
		httpx.WriteError(w, http.StatusServiceUnavailable, "AI disabled (set FORGED_AI_API_KEY)")
		return
	}
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required to trigger reindex")
		return
	}

	// Best-effort upper bound on number of files to embed in one pass. Reading
	// the entire tree could embed thousands of files — at OpenAI rates this is
	// fractions of a cent but at provider rate limits (RPM) it could take
	// minutes. We cap to 200 files per reindex; users can re-run.
	const maxFilesPerPass = 200

	go h.indexRepoFiles(repo, maxFilesPerPass)

	httpx.WriteJSON(w, http.StatusAccepted, map[string]any{
		"queued":          true,
		"max_files_pass":  maxFilesPerPass,
		"current_indexed": mustCountEmbeddings(h, repo.ID),
		"hint":            "run again if you have more than max_files_pass files",
	})
}

func mustCountEmbeddings(h *Handler, repoID int64) int {
	n, _ := h.Store.CountEmbeddings(context.Background(), repoID)
	return n
}

// indexRepoFiles walks the default branch and embeds every text-ish file up
// to maxFiles. Skips: binary files (decided by content sniff), large files
// (> 64 KB), and files whose path is in a deny-glob (node_modules, .git,
// generated artifacts).
//
// This runs in a background goroutine; errors are logged not returned.
func (h *Handler) indexRepoFiles(repo *store.Repo, maxFiles int) {
	ctx, cancel := context.WithTimeout(context.Background(), 10*60*1_000_000_000) // 10 min cap
	defer cancel()

	// Walk the default branch BFS-style via the existing Tree() helper. The
	// 200-file cap means we don't actually descend deeply — once we've found
	// enough candidate files in the breadth-first pass, we stop.
	branch := repo.DefaultBranch
	if branch == "" {
		branch = "main"
	}
	paths := walkRepoFiles(h, repo.OwnerUsername, repo.Name, branch, maxFiles*3)
	indexed := 0
	for _, p := range paths {
		if indexed >= maxFiles {
			break
		}
		if shouldSkipPath(p) {
			continue
		}
		data, err := h.Git.Blob(repo.OwnerUsername, repo.Name, repo.DefaultBranch, p)
		if err != nil {
			continue
		}
		if len(data) == 0 || len(data) > 64*1024 {
			continue
		}
		if !looksLikeText(data) {
			continue
		}
		text := string(data)
		sum := sha256.Sum256(data)
		sha := hex.EncodeToString(sum[:])

		vecs, err := h.AI.Embed(ctx, []string{text})
		if err != nil {
			slog.Info("reindex: embed failed", "path", p, "err", err)
			continue
		}
		if len(vecs) == 0 {
			continue
		}
		snippet := text
		if len(snippet) > 800 {
			snippet = snippet[:800]
		}
		if err := h.Store.UpsertEmbedding(ctx, store.CodeEmbedding{
			RepoID:   repo.ID,
			FilePath: p,
			SHA256:   sha,
			Dim:      len(vecs[0]),
			Vector:   vecs[0],
			Snippet:  snippet,
		}); err != nil {
			slog.Info("reindex: upsert failed", "path", p, "err", err)
			continue
		}
		indexed++
	}
	slog.Info("reindex: complete", "repo", repo.ID, "files_indexed", indexed)
}

// walkRepoFiles performs a breadth-first walk of the repo tree up to the
// given budget, returning candidate file paths (excluding directories and
// hard-denied folders). Stops early once budget paths have been collected so
// huge repos don't burn time discovering files we'll never embed.
func walkRepoFiles(h *Handler, owner, name, branch string, budget int) []string {
	out := make([]string, 0, budget)
	queue := []string{""} // empty = root
	for len(queue) > 0 && len(out) < budget {
		dir := queue[0]
		queue = queue[1:]
		entries, err := h.Git.Tree(owner, name, branch, dir)
		if err != nil {
			continue
		}
		for _, e := range entries {
			path := e.Name
			if dir != "" {
				path = dir + "/" + e.Name
			}
			if shouldSkipPath(path + "/") {
				continue
			}
			switch e.Type {
			case "tree":
				queue = append(queue, path)
			case "blob":
				if len(out) >= budget {
					return out
				}
				out = append(out, path)
			}
		}
	}
	return out
}

func shouldSkipPath(p string) bool {
	// Cheap deny-list of well-known build/vendor directories. Not exhaustive —
	// a more thorough version would consult .gitignore (forged doesn't parse
	// .gitignore yet) or a user-provided .forged-index-ignore.
	denyDirs := []string{
		"node_modules/", ".git/", ".github/", "dist/", "build/", "out/",
		"target/", ".next/", ".nuxt/", "vendor/", ".venv/", "__pycache__/",
	}
	for _, d := range denyDirs {
		if strings.HasPrefix(p, d) || strings.Contains(p, "/"+d) {
			return true
		}
	}
	ext := filepath.Ext(p)
	denyExts := map[string]bool{
		".png": true, ".jpg": true, ".jpeg": true, ".gif": true, ".webp": true,
		".pdf": true, ".zip": true, ".tar": true, ".gz": true, ".bz2": true,
		".woff": true, ".woff2": true, ".ttf": true, ".eot": true, ".otf": true,
		".mp3": true, ".mp4": true, ".webm": true, ".mov": true,
		".exe": true, ".dll": true, ".so": true, ".dylib": true, ".bin": true,
	}
	return denyExts[strings.ToLower(ext)]
}

func looksLikeText(data []byte) bool {
	// Heuristic: a file is "text" if its first 512 bytes contain no NUL byte.
	// Catches the vast majority of real binary files; the cost of indexing a
	// false-positive (e.g., a font we couldn't classify) is one wasted embed
	// call, not a correctness issue.
	n := len(data)
	if n > 512 {
		n = 512
	}
	for i := 0; i < n; i++ {
		if data[i] == 0 {
			return false
		}
	}
	return true
}

// ---- C3: pipeline diagnoses listing -----------------------------------------

func (h *Handler) handleListPipelineDiagnoses(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanRead(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "read access required")
		return
	}
	idStr := chi.URLParam(r, "id")
	id, err := strconv.ParseInt(idStr, 10, 64)
	if err != nil || id <= 0 {
		httpx.WriteError(w, http.StatusBadRequest, "invalid pipeline id")
		return
	}
	rows, err := h.Store.ListPipelineDiagnoses(r.Context(), id)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]map[string]any, 0, len(rows))
	for _, d := range rows {
		entry := map[string]any{
			"id":         d.ID,
			"body":       d.Body,
			"model":      d.Model,
			"created_at": d.CreatedAt,
		}
		if d.JobID != nil {
			entry["job_id"] = *d.JobID
		}
		out = append(out, entry)
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}
