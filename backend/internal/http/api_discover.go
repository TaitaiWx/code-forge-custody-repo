package http

import (
	"context"
	"encoding/csv"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"os"
	"strconv"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/importer"
	"github.com/fengwenxuan/forged/internal/notify"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- Web file edit (create/update) ---

type fileEditReq struct {
	Branch  string `json:"branch"`
	Path    string `json:"path"`
	Content string `json:"content"`
	Message string `json:"message"`
}

func (h *Handler) handleFileEdit(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	if repo.IsArchived {
		writeError(w, http.StatusForbidden, "repo is archived")
		return
	}
	var req fileEditReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.Branch == "" {
		req.Branch = repo.DefaultBranch
	}
	sha, err := h.git.FileEdit(repo.OwnerUsername, repo.Name, req.Branch, req.Path, req.Content, u.Username, u.Email, req.Message)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	// Trigger same post-push pipeline as a regular git push.
	go func() {
		before := map[string]string{"refs/heads/" + req.Branch: "(via web edit)"}
		after, _ := h.git.Snapshot(repo.OwnerUsername, repo.Name)
		_ = before // we only care about firing the hook for this branch
		h.runPushHook(context.Background(), repo, map[string]string{}, after, u.Username)
	}()
	writeJSON(w, http.StatusOK, map[string]any{"sha": sha, "branch": req.Branch})
}

type fileDeleteReq struct {
	Branch  string `json:"branch"`
	Path    string `json:"path"`
	Message string `json:"message"`
}

func (h *Handler) handleFileDelete(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	if repo.IsArchived {
		writeError(w, http.StatusForbidden, "repo is archived")
		return
	}
	var req fileDeleteReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.Branch == "" {
		req.Branch = repo.DefaultBranch
	}
	sha, err := h.git.FileDelete(repo.OwnerUsername, repo.Name, req.Branch, req.Path, u.Username, u.Email, req.Message)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"sha": sha, "branch": req.Branch})
}

// --- Reactions ---

type reactionReq struct {
	Emoji string `json:"emoji"`
}

func (h *Handler) reactionRoute(targetKind string) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		u := auth.FromContext(r.Context())
		id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
		if err != nil {
			writeError(w, http.StatusBadRequest, "invalid id")
			return
		}
		switch r.Method {
		case http.MethodGet:
			summaries, err := h.store.ListReactions(r.Context(), targetKind, id, u.ID)
			if err != nil {
				writeError(w, http.StatusInternalServerError, err.Error())
				return
			}
			writeJSON(w, http.StatusOK, summaries)
		case http.MethodPost:
			var req reactionReq
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				writeError(w, http.StatusBadRequest, "invalid json")
				return
			}
			if _, err := h.store.AddReaction(r.Context(), targetKind, id, u.ID, req.Emoji); err != nil {
				writeError(w, http.StatusBadRequest, err.Error())
				return
			}
			summaries, _ := h.store.ListReactions(r.Context(), targetKind, id, u.ID)
			writeJSON(w, http.StatusOK, summaries)
		case http.MethodDelete:
			emoji := r.URL.Query().Get("emoji")
			if err := h.store.RemoveReaction(r.Context(), targetKind, id, u.ID, emoji); err != nil {
				writeError(w, http.StatusInternalServerError, err.Error())
				return
			}
			summaries, _ := h.store.ListReactions(r.Context(), targetKind, id, u.ID)
			writeJSON(w, http.StatusOK, summaries)
		default:
			w.Header().Set("Allow", "GET, POST, DELETE")
			writeError(w, http.StatusMethodNotAllowed, "method not allowed")
		}
	}
}

// --- Audit log CSV export ---

func (h *Handler) handleAuditExport(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	acts, err := h.store.ExportActivity(r.Context(), nil)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.Header().Set("Content-Type", "text/csv; charset=utf-8")
	w.Header().Set("Content-Disposition", `attachment; filename="forged-audit.csv"`)
	cw := csv.NewWriter(w)
	_ = cw.Write([]string{"id", "created_at", "actor", "kind", "repo_id", "payload_json"})
	for _, a := range acts {
		repoIDStr := ""
		if a.RepoID != nil {
			repoIDStr = strconv.FormatInt(*a.RepoID, 10)
		}
		payload, _ := json.Marshal(a.Payload)
		_ = cw.Write([]string{
			strconv.FormatInt(a.ID, 10),
			a.CreatedAt.Format("2006-01-02T15:04:05Z"),
			a.ActorName,
			a.Kind,
			repoIDStr,
			string(payload),
		})
	}
	cw.Flush()
}

// --- Discover (public repos sorted by stars/recency) ---

type discoverDTO struct {
	Owner       string   `json:"owner"`
	Name        string   `json:"name"`
	Description string   `json:"description"`
	Stars       int      `json:"stars"`
	UpdatedAt   string   `json:"updated_at"`
	Topics      []string `json:"topics,omitempty"`
	License     string   `json:"license,omitempty"`
}

func (h *Handler) handleDiscover(w http.ResponseWriter, r *http.Request) {
	sortBy := r.URL.Query().Get("sort") // "stars" | "recent"
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	repos, err := h.store.DiscoverPublicRepos(r.Context(), sortBy, limit)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]discoverDTO, 0, len(repos))
	for _, dr := range repos {
		topics, _ := h.store.ListRepoTopics(r.Context(), dr.Repo.ID)
		spdx, _, _ := h.store.GetRepoLicense(r.Context(), dr.Repo.ID)
		out = append(out, discoverDTO{
			Owner: dr.Repo.OwnerUsername, Name: dr.Repo.Name, Description: dr.Repo.Description,
			Stars: dr.StarCount, UpdatedAt: dr.Repo.UpdatedAt.Format("2006-01-02T15:04:05Z"),
			Topics: topics, License: spdx,
		})
	}
	writeJSON(w, http.StatusOK, out)
}

// --- GitHub / generic git URL import ---

type importReq struct {
	URL   string `json:"url"`
	Name  string `json:"name"`  // optional override
	Token string `json:"token"` // optional auth token
}

func (h *Handler) handleImportStart(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req importReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.URL == "" {
		writeError(w, http.StatusBadRequest, "url required")
		return
	}
	name := req.Name
	if name == "" {
		name = importer.SuggestNameFromURL(req.URL)
	}
	if !validRepoName(name) {
		writeError(w, http.StatusBadRequest, "invalid name (couldn't infer; pass `name`)")
		return
	}
	if _, err := h.store.GetRepo(r.Context(), u.Username, name); err == nil {
		writeError(w, http.StatusConflict, "you already have a repo with that name")
		return
	}
	id, err := h.store.CreateImport(r.Context(), u.ID, req.URL)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	go h.runImport(id, u, req.URL, name, req.Token)
	writeJSON(w, http.StatusAccepted, map[string]any{"import_id": id})
}

func (h *Handler) runImport(importID int64, u *store.User, sourceURL, name, token string) {
	// Cap at 30m. Anything larger is almost certainly a network stall — the
	// customer should see a real error instead of a job that hangs forever.
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Minute)
	defer cancel()
	_ = h.store.UpdateImport(ctx, importID, "running", "", nil)
	dest := h.git.Path(u.Username, name)
	res, err := importer.CloneAny(ctx, sourceURL, dest, token)
	if err != nil {
		// If the on-disk dir was partially created by git, clean it up so
		// re-import doesn't fail with "destination already exists".
		_ = os.RemoveAll(dest)
		msg := err.Error()
		if errors.Is(ctx.Err(), context.DeadlineExceeded) {
			msg = "import timed out after 30m (network stall or repo too large): " + msg
		}
		_ = h.store.UpdateImport(ctx, importID, "failure", msg, nil)
		return
	}
	defaultBranch := strings.TrimPrefix(res.HEAD, "refs/heads/")
	if defaultBranch == "" {
		defaultBranch = "main"
	}
	repoID, err := h.store.CreateRepo(ctx, u.ID, name, "Imported from "+sourceURL, false)
	if err != nil {
		_ = h.store.UpdateImport(ctx, importID, "failure", "create repo row: "+err.Error(), nil)
		return
	}
	_ = h.git.WritePreReceiveHook(dest)
	_ = h.store.IndexEntity(ctx, "repo", repoID, u.Username+"/"+name, "Imported from "+sourceURL)
	h.store.RecordActivity(ctx, repoID, u.ID, "repo.imported", map[string]any{
		"source_url": sourceURL, "branches": res.BranchCount,
	})
	_ = h.store.UpdateImport(ctx, importID, "success", "", &repoID)
	slog.Info("import complete", "user", u.Username, "name", name, "branches", res.BranchCount)
}

func (h *Handler) handleImportStatus(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid id")
		return
	}
	im, err := h.store.GetImport(r.Context(), id)
	if err != nil {
		writeError(w, http.StatusNotFound, "import not found")
		return
	}
	if im.UserID != u.ID && !u.IsAdmin {
		writeError(w, http.StatusForbidden, "not yours")
		return
	}
	out := map[string]any{
		"id": im.ID, "url": im.SourceURL, "status": im.Status, "error": im.Error,
		"created_at": im.CreatedAt.Format("2006-01-02T15:04:05Z"),
	}
	if im.TargetRepo != nil {
		out["target_repo_id"] = *im.TargetRepo
	}
	if im.FinishedAt != nil {
		out["finished_at"] = im.FinishedAt.Format("2006-01-02T15:04:05Z")
	}
	writeJSON(w, http.StatusOK, out)
}

func (h *Handler) handleImportList(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	ims, err := h.store.ListImports(r.Context(), u.ID, 30)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]map[string]any, 0, len(ims))
	for _, im := range ims {
		row := map[string]any{
			"id": im.ID, "url": im.SourceURL, "status": im.Status, "error": im.Error,
			"created_at": im.CreatedAt.Format("2006-01-02T15:04:05Z"),
		}
		if im.TargetRepo != nil {
			row["target_repo_id"] = *im.TargetRepo
		}
		out = append(out, row)
	}
	writeJSON(w, http.StatusOK, out)
}

// --- MCP server endpoint ---

func (h *Handler) handleMCP(w http.ResponseWriter, r *http.Request) {
	if h.mcp == nil {
		writeError(w, http.StatusServiceUnavailable, "mcp not initialized")
		return
	}
	body, err := io.ReadAll(r.Body)
	if err != nil {
		writeError(w, http.StatusBadRequest, "read body: "+err.Error())
		return
	}
	resp, err := h.mcp.Handle(r.Context(), auth.FromContext(r.Context()), body)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if resp == nil {
		// JSON-RPC notification: no response body (MCP Streamable HTTP → 202).
		w.WriteHeader(http.StatusAccepted)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	w.Write(resp)
}

// helper to silence imports if any code is later trimmed
var _ = errors.New
var _ = notify.ExtractMentions
