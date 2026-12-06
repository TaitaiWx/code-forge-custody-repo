package repo

import (
	"encoding/json"
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// ---------- Clone URLs (visible on every repo page) ----------
//
// Exposes the externally-correct clone URLs so the UI can render copy-to-
// clipboard widgets without having to reconstruct the host (which it can't
// reliably do behind a reverse proxy).

type repoCloneURLsResp struct {
	HTTPURL       string `json:"http_url"`
	HTTPURLAuthed string `json:"http_url_authed"` // includes the current username
	SSHURL        string `json:"ssh_url"`
	SSHHost       string `json:"ssh_host"`
}

func (h *Handler) GetCloneURLs(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	httpURL, sshURL := h.RepoCloneURLs(r, repo.OwnerUsername, repo.Name)
	authed := httpURL
	if u := auth.FromContext(r.Context()); u != nil && u.Username != "" {
		// e.g. https://alice@forge.example.com/owner/name.git
		// Browsers/git both honor user@host. Keeps push prompts to just the password.
		if i := strings.Index(httpURL, "://"); i >= 0 {
			authed = httpURL[:i+3] + u.Username + "@" + httpURL[i+3:]
		}
	}
	httpx.WriteJSON(w, http.StatusOK, repoCloneURLsResp{
		HTTPURL: httpURL, HTTPURLAuthed: authed,
		SSHURL: sshURL, SSHHost: h.PublicSSHHost(r),
	})
}

// ---------- Empty-repo state + Init README ----------

type repoEmptyResp struct {
	Empty     bool   `json:"empty"`
	Owner     string `json:"owner"`
	Name      string `json:"name"`
	HTTPURL   string `json:"http_url"`
	SSHURL    string `json:"ssh_url"`
	DefaultBr string `json:"default_branch"`
}

func (h *Handler) RepoEmptyState(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	empty, err := h.Git.IsEmpty(repo.OwnerUsername, repo.Name)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpURL, sshURL := h.RepoCloneURLs(r, repo.OwnerUsername, repo.Name)
	httpx.WriteJSON(w, http.StatusOK, repoEmptyResp{
		Empty: empty, Owner: repo.OwnerUsername, Name: repo.Name,
		HTTPURL: httpURL, SSHURL: sshURL,
		DefaultBr: repo.DefaultBranch,
	})
}

type initReadmeReq struct {
	Filename string `json:"filename"` // optional, default README.md
	Content  string `json:"content"`  // optional, default "# <name>\n"
	Message  string `json:"message"`  // optional, default "Initial commit"
	Branch   string `json:"branch"`   // optional, default repo.DefaultBranch
}

func (h *Handler) InitRepoREADME(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	empty, err := h.Git.IsEmpty(repo.OwnerUsername, repo.Name)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if !empty {
		httpx.WriteError(w, http.StatusConflict, "repo is not empty")
		return
	}
	var req initReadmeReq
	_ = json.NewDecoder(r.Body).Decode(&req)
	if req.Filename == "" {
		req.Filename = "README.md"
	}
	if req.Content == "" {
		req.Content = "# " + repo.Name + "\n\n" + repo.Description + "\n"
	}
	if req.Message == "" {
		req.Message = "Initial commit"
	}
	if req.Branch == "" {
		req.Branch = repo.DefaultBranch
	}
	if repo.IsArchived {
		httpx.WriteError(w, http.StatusForbidden, "repo is archived")
		return
	}
	if !h.AllowBranchCreation(w, r, repo, req.Branch) {
		return
	}
	if err := h.CheckWebSecretContent(r.Context(), repo.ID, u.Username, req.Content, req.Message); err != nil {
		writeFileUpdateError(w, err)
		return
	}
	publish, _ := h.RepoPublisher(r.Context(), repo.ID, u.Username, nil)
	sha, err := h.Git.InitFirstCommitFiles(r.Context(), repo.OwnerUsername, repo.Name, req.Branch,
		map[string]string{req.Filename: req.Content}, u.Username, u.Email, req.Message, publish)
	if err != nil {
		writeFileUpdateError(w, err)
		return
	}
	h.Store.RecordActivity(r.Context(), repo.ID, u.ID, "repo.init", map[string]any{
		"branch": req.Branch, "sha": sha, "file": req.Filename,
	})
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{
		"sha": sha, "branch": req.Branch, "file": req.Filename,
	})
}
