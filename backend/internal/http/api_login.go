package http

import (
	"context"
	"encoding/json"
	"net/http"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/ai"
	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	forgedssh "github.com/fengwenxuan/forged/internal/ssh"
)

// ---------- SSH host fingerprint (public) ----------
//
// Lets the empty-repo onboarding panel display the host key so users can
// pre-trust it (no scary "host key changed" warning on first push).

func (h *Handler) handleSSHFingerprint(w http.ResponseWriter, r *http.Request) {
	if h.HostKeyPath == "" {
		httpx.WriteJSON(w, http.StatusOK, map[string]any{"fingerprint": "", "public_key": ""})
		return
	}
	fp, pub, err := forgedssh.HostFingerprint(h.HostKeyPath)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"fingerprint": fp,
		"public_key":  strings.TrimSpace(pub),
		"host":        h.SSHAddr,
	})
}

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

func (h *Handler) handleRepoCloneURLs(w http.ResponseWriter, r *http.Request) {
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

func (h *Handler) handleRepoEmptyState(w http.ResponseWriter, r *http.Request) {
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

func (h *Handler) handleInitRepoREADME(w http.ResponseWriter, r *http.Request) {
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
	sha, err := h.Git.InitFirstCommit(
		repo.OwnerUsername, repo.Name, req.Branch,
		req.Filename, req.Content,
		u.Username, u.Email, req.Message,
	)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	h.Store.RecordActivity(r.Context(), repo.ID, u.ID, "repo.init", map[string]any{
		"branch": req.Branch, "sha": sha, "file": req.Filename,
	})
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{
		"sha": sha, "branch": req.Branch, "file": req.Filename,
	})
}

// ---------- Admin: test SMTP + test AI ----------

type testSMTPReq struct {
	To string `json:"to"`
}

func (h *Handler) handleTestSMTP(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	if h.Notify == nil || !h.Notify.MailerEnabled() {
		httpx.WriteError(w, http.StatusBadRequest, "SMTP not configured (set FORGED_SMTP_HOST etc.)")
		return
	}
	var req testSMTPReq
	_ = json.NewDecoder(r.Body).Decode(&req)
	to := strings.TrimSpace(req.To)
	if to == "" {
		// Default to the admin's own email.
		u := auth.FromContext(r.Context())
		to = u.Email
	}
	body := "This is a test email from forged. If you received it, SMTP is configured correctly.\n\n-- forged"
	if err := h.Notify.SendTestEmail(to, "[forged] SMTP test", body); err != nil {
		httpx.WriteError(w, http.StatusBadGateway, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"sent": true, "to": to})
}

func (h *Handler) handleTestAI(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	if h.AI == nil || !h.AI.Enabled() {
		httpx.WriteError(w, http.StatusBadRequest, "AI provider not configured (set FORGED_AI_API_KEY etc.)")
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 15*time.Second)
	defer cancel()
	reply, err := h.AI.Chat(ctx, []ai.Message{
		{Role: "user", Content: "Reply with the single word 'pong'."},
	})
	if err != nil {
		httpx.WriteError(w, http.StatusBadGateway, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"ok": true, "model": h.AI.Model(), "reply": reply})
}

// ---------- Login last_seen tracking ----------
//
// We don't add a new endpoint — handleLogin already calls auth.Login and we
// just record the timestamp on the user row after a successful session.
// (Last-login timestamp tracking lives in auth.Service.Login + the TOTP
// step-2 handler — we don't need a separate helper here.)
