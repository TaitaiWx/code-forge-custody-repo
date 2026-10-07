package http

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- PR drafts: toggle and create ---

type prDraftReq struct {
	Draft bool `json:"draft"`
}

func (h *Handler) handlePRSetDraft(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if u.ID != pr.AuthorID && !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "only the author or a maintainer can change draft state")
		return
	}
	var req prDraftReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.Store.SetPRDraft(r.Context(), pr.ID, req.Draft); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out, _ := h.Store.GetPRByID(r.Context(), pr.ID)
	httpx.WriteJSON(w, http.StatusOK, toPRDTO(out))
}

// --- 2FA TOTP ---

type totpEnrollResp struct {
	Secret string `json:"secret"`
	URL    string `json:"otpauth_url"`
}

func (h *Handler) handleTOTPStatus(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	_, enabled, _ := h.Store.GetTOTP(r.Context(), u.ID)
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"enabled": enabled})
}

func (h *Handler) handleTOTPEnroll(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	secret, err := auth.GenerateSecret()
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	// Store as not-yet-enabled — will flip to enabled after verify.
	if err := h.Store.SetTOTPSecret(r.Context(), u.ID, secret, false); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, totpEnrollResp{
		Secret: secret,
		URL:    auth.OTPAuthURL("forged", u.Username, secret),
	})
}

type totpVerifyReq struct {
	Code string `json:"code"`
}

func (h *Handler) handleTOTPVerify(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	secret, _, _ := h.Store.GetTOTP(r.Context(), u.ID)
	if secret == "" {
		httpx.WriteError(w, http.StatusBadRequest, "no enrollment in progress; call /enroll first")
		return
	}
	var req totpVerifyReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if !auth.VerifyCode(secret, req.Code, time.Now()) {
		httpx.WriteError(w, http.StatusForbidden, "code did not match")
		return
	}
	if err := h.Store.SetTOTPSecret(r.Context(), u.ID, secret, true); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	// Generate 10 one-shot recovery codes; surface in the response so the
	// user can save them. Subsequent calls to /account/totp/recovery-codes
	// regenerate (and invalidate the old set).
	codes, err := h.Store.GenerateTOTPRecoveryCodes(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "auth.2fa_enable", "user", u.ID, u.Username, nil)
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"recovery_codes": codes})
}

func (h *Handler) handleTOTPDisable(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req totpVerifyReq // reuse: code field
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	secret, enabled, _ := h.Store.GetTOTP(r.Context(), u.ID)
	if !enabled {
		httpx.WriteError(w, http.StatusBadRequest, "2FA not enabled")
		return
	}
	if !auth.VerifyCode(secret, req.Code, time.Now()) {
		httpx.WriteError(w, http.StatusForbidden, "code did not match")
		return
	}
	if err := h.Store.SetTOTPSecret(r.Context(), u.ID, "", false); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "auth.2fa_disable", "user", u.ID, u.Username, nil)
	w.WriteHeader(http.StatusNoContent)
}

// --- GPG keys ---

type gpgKeyDTO struct {
	ID          int64  `json:"id"`
	KeyID       string `json:"key_id"`
	Fingerprint string `json:"fingerprint"`
	Emails      string `json:"emails"`
	CreatedAt   string `json:"created_at"`
}

func (h *Handler) handleListGPGKeys(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	keys, err := h.Store.ListGPGKeys(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]gpgKeyDTO, 0, len(keys))
	for _, k := range keys {
		out = append(out, gpgKeyDTO{
			ID: k.ID, KeyID: k.KeyID, Fingerprint: k.Fingerprint, Emails: k.Emails,
			CreatedAt: k.CreatedAt.Format("2006-01-02T15:04:05Z"),
		})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type addGPGKeyReq struct {
	PublicKey string `json:"public_key"` // ASCII-armored
}

func (h *Handler) handleAddGPGKey(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req addGPGKeyReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	keyID, fp, emails, err := gitsvc.FingerprintFromArmoredKey(req.PublicKey)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid armored key: "+err.Error())
		return
	}
	id, err := h.Store.AddGPGKey(r.Context(), u.ID, keyID, fp, req.PublicKey, emails)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id, "key_id": keyID, "fingerprint": fp, "emails": emails})
}

func (h *Handler) handleDeleteGPGKey(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	if err := h.Store.DeleteGPGKey(r.Context(), u.ID, id); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

// VerifyCommitSignature: backend cache or fresh check.
type verificationDTO struct {
	Verified bool   `json:"verified"`
	Signed   bool   `json:"signed"`
	Signer   string `json:"signer"`
	Method   string `json:"method"`
}

func (h *Handler) handleVerifyCommit(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	hash := chi.URLParam(r, "hash")
	if cached, err := h.Store.GetCommitSignature(r.Context(), repo.ID, hash); err == nil {
		httpx.WriteJSON(w, http.StatusOK, verificationDTO{
			Verified: cached.Verified, Signed: cached.Method != "",
			Signer: cached.Signer, Method: cached.Method,
		})
		return
	}
	info, err := h.Git.ReadCommitSignature(repo.OwnerUsername, repo.Name, hash)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, err.Error())
		return
	}
	out := verificationDTO{Signed: info.Signed}
	if info.Signed {
		// Try to find a matching key. We try every key any user has uploaded
		// (shared keyring). For multi-tenant deployments you'd scope per repo
		// or by author email — simple keyring is fine for self-host.
		users, _ := h.Store.ListUsers(r.Context())
		var ok bool
		for _, u := range users {
			keys, _ := h.Store.ListGPGKeys(r.Context(), u.ID)
			for _, k := range keys {
				if signer, err := gitsvc.VerifyArmoredSignature(info.SignedData, info.SignatureASC, k.PublicKey); err == nil {
					out.Verified = true
					out.Signer = signer
					out.Method = "gpg"
					ok = true
					break
				}
			}
			if ok {
				break
			}
		}
		_ = h.Store.PutCommitSignature(r.Context(), repo.ID, hash, out.Verified, out.Signer, out.Method)
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

// --- Site-wide entity search (users + repos) — extends /api/search ---

func (h *Handler) handleEntitySearch(w http.ResponseWriter, r *http.Request) {
	q := strings.TrimSpace(r.URL.Query().Get("q"))
	if q == "" {
		httpx.WriteJSON(w, http.StatusOK, []any{})
		return
	}
	hits, err := h.Store.SearchEntities(r.Context(), q, 20)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, hits)
}

// --- Maintenance mode ---

type maintReq struct {
	Enabled bool   `json:"enabled"`
	Message string `json:"message"`
}

func (h *Handler) handleMaintenance(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	if r.Method == http.MethodGet {
		ss, _ := h.Store.GetSiteSettings(r.Context())
		httpx.WriteJSON(w, http.StatusOK, map[string]any{"enabled": ss.Maintenance, "message": ss.MaintenanceMsg})
		return
	}
	var req maintReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.Store.SetMaintenance(r.Context(), req.Enabled, req.Message); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"enabled": req.Enabled, "message": req.Message})
}

// --- OpenAPI docs ---

func (h *Handler) handleOpenAPI(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "application/json")
	w.Write([]byte(openAPISpec))
}

func (h *Handler) handleOpenAPIUI(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Write([]byte(swaggerUIHTML))
}

const openAPISpec = `{
  "openapi": "3.0.0",
  "info": {"title": "forged API", "version": "1.0.0",
    "description": "Auto-generated reference. See https://github.com/forged/docs for tutorials."},
  "servers": [{"url": "/", "description": "this instance"}],
  "tags": [
    {"name": "auth"}, {"name": "repos"}, {"name": "git"}, {"name": "prs"},
    {"name": "issues"}, {"name": "ci"}, {"name": "ai"}, {"name": "admin"}
  ],
  "paths": {
    "/api/auth/login": {"post": {"tags":["auth"], "summary": "Sign in", "responses": {"200": {"description": "user"}}}},
    "/api/auth/logout": {"post": {"tags":["auth"], "summary": "Sign out", "responses": {"204": {"description": "ok"}}}},
    "/api/auth/me": {"get": {"tags":["auth"], "summary": "Current user", "responses": {"200": {"description": "user"}}}},
    "/api/repos": {
      "get": {"tags":["repos"], "summary": "List repos", "responses": {"200": {"description": "repos"}}},
      "post": {"tags":["repos"], "summary": "Create repo", "responses": {"201": {"description": "repo"}}}
    },
    "/api/repos/{owner}/{name}": {
      "get": {"tags":["repos"], "summary": "Get repo", "responses": {"200": {"description": "repo"}}},
      "patch": {"tags":["repos"], "summary": "Update repo", "responses": {"200": {"description": "repo"}}},
      "delete": {"tags":["repos"], "summary": "Delete repo", "responses": {"204": {"description": "ok"}}}
    },
    "/api/repos/{owner}/{name}/branches": {"get": {"tags":["git"], "summary": "List branches", "responses": {"200": {"description":"branches"}}}},
    "/api/repos/{owner}/{name}/commits": {"get": {"tags":["git"], "summary": "List commits", "responses": {"200": {"description":"commits"}}}},
    "/api/repos/{owner}/{name}/commits/{hash}": {"get": {"tags":["git"], "summary": "Commit detail with diff", "responses": {"200": {"description":"detail"}}}},
    "/api/repos/{owner}/{name}/compare": {"get": {"tags":["git"], "summary": "Compare two refs", "responses": {"200": {"description":"compare"}}}},
    "/api/repos/{owner}/{name}/tree/{ref}/{path}": {"get": {"tags":["git"], "summary": "Tree at ref/path", "responses": {"200": {"description":"tree"}}}},
    "/api/repos/{owner}/{name}/blob/{ref}/{path}": {"get": {"tags":["git"], "summary": "Blob at ref/path", "responses": {"200": {"description":"raw bytes"}}}},
    "/api/repos/{owner}/{name}/history/{ref}/{path}": {"get": {"tags":["git"], "summary": "File commit history", "responses": {"200": {"description":"commits"}}}},
    "/api/repos/{owner}/{name}/blame/{ref}/{path}": {"get": {"tags":["git"], "summary": "File blame", "responses": {"200": {"description":"lines"}}}},
    "/api/repos/{owner}/{name}/prs": {
      "get": {"tags":["prs"], "summary": "List PRs", "responses": {"200": {"description":"prs"}}},
      "post": {"tags":["prs"], "summary": "Open PR", "responses": {"201": {"description":"pr"}}}
    },
    "/api/repos/{owner}/{name}/prs/{number}/diff": {"get": {"tags":["prs"], "summary": "PR diff", "responses": {"200": {"description":"diff"}}}},
    "/api/repos/{owner}/{name}/prs/{number}/action": {"post": {"tags":["prs"], "summary": "Merge / close / reopen (style: ff/squash/rebase)", "responses": {"200": {"description":"pr"}}}},
    "/api/repos/{owner}/{name}/prs/{number}/draft": {"post": {"tags":["prs"], "summary": "Toggle draft state", "responses": {"200": {"description":"pr"}}}},
    "/api/repos/{owner}/{name}/prs/{number}/ai-review": {"post": {"tags":["ai"], "summary": "Run AI review on PR diff", "responses": {"200": {"description":"comments"}}}},
    "/api/repos/{owner}/{name}/prs/{number}/ai-nudge": {"post": {"tags":["ai"], "summary": "Diagnose what a stalled open PR is blocked on and draft a review comment + chat nudge (nothing is persisted)",
      "requestBody": {"required": false, "content": {"application/json": {"schema": {"type":"object", "properties": {"lang": {"type":"string", "enum":["zh","en"]}}}}}},
      "responses": {
        "200": {"description":"nudge", "content": {"application/json": {"schema": {"type":"object", "properties": {
          "headline": {"type":"string"},
          "blocked_on": {"type":"string", "enum":["author","reviewer","ci","scope","unknown"]},
          "review_comment": {"type":"string"},
          "nudge_message": {"type":"string"},
          "next_action": {"type":"string"},
          "stats": {"type":"object", "properties": {
            "days_open": {"type":"integer"}, "days_idle": {"type":"integer"},
            "reviewers": {"type":"array", "items": {"type":"object"}},
            "comment_count": {"type":"integer"}, "files_changed": {"type":"integer"},
            "additions": {"type":"integer"}, "deletions": {"type":"integer"},
            "pipeline_state": {"type":"string"}}},
          "model": {"type":"string"}}}}}},
        "400": {"description":"PR is not open"},
        "503": {"description":"AI not configured"}}}},
    "/api/repos/{owner}/{name}/ai/risk-files": {"post": {"tags":["ai"], "summary": "Rank high-churn files on the default branch by refactor risk (churn, authors, missing tests)",
      "requestBody": {"required": false, "content": {"application/json": {"schema": {"type":"object", "properties": {
        "days": {"type":"integer", "minimum":1, "maximum":365, "default":90},
        "lang": {"type":"string", "enum":["zh","en"]}}}}}},
      "responses": {
        "200": {"description":"risk report", "content": {"application/json": {"schema": {"type":"object", "properties": {
          "headline": {"type":"string"},
          "picks": {"type":"array", "items": {"type":"object", "properties": {
            "path": {"type":"string"}, "why_risky": {"type":"string"}, "refactor_suggestion": {"type":"string"}}}},
          "files": {"type":"array", "items": {"type":"object", "properties": {
            "path": {"type":"string"}, "commits": {"type":"integer"}, "authors": {"type":"integer"},
            "has_test_pair": {"type":"boolean"}, "last_modified": {"type":"string", "format":"date"}}}},
          "lookback_days": {"type":"integer"},
          "model": {"type":"string"}}}}}},
        "503": {"description":"AI not configured"}}}},
    "/api/repos/{owner}/{name}/issues": {
      "get": {"tags":["issues"], "summary": "List issues", "responses": {"200": {"description":"issues"}}},
      "post": {"tags":["issues"], "summary": "Open issue", "responses": {"201": {"description":"issue"}}}
    },
    "/api/repos/{owner}/{name}/pipelines": {"get": {"tags":["ci"], "summary": "List pipelines", "responses": {"200": {"description":"pipelines"}}}},
    "/api/repos/{owner}/{name}/pipelines/dispatch": {"post": {"tags":["ci"], "summary": "Trigger workflow_dispatch", "responses": {"200": {"description":"pipeline_id"}}}},
    "/api/repos/{owner}/{name}/jobs/{job_id}/logs/stream": {"get": {"tags":["ci"], "summary": "SSE stream of job logs", "responses": {"200": {"description":"event-stream"}}}},
    "/api/ai/explain": {"post": {"tags":["ai"], "summary": "Explain a code chunk", "responses": {"200": {"description":"markdown"}}}},
    "/api/ai/commit-msg": {"post": {"tags":["ai"], "summary": "Suggest a commit message from a diff", "responses": {"200": {"description":"msg"}}}},
    "/api/admin/users": {
      "get": {"tags":["admin"], "summary": "List users (paginated)", "responses": {"200": {"description":"users"}}},
      "post": {"tags":["admin"], "summary": "Create user (auto-generates password if omitted)", "responses": {"201": {"description":"user"}}}
    },
    "/api/admin/users/{username}": {"delete": {"tags":["admin"], "summary": "Delete user", "responses": {"204": {"description":"ok"}}}},
    "/api/admin/users/{username}/reset-password": {"post": {"tags":["admin"], "summary": "Reset password (returns generated_password, wipes sessions)", "responses": {"200": {"description":"new password"}}}},
    "/api/admin/users/{username}/admin": {"post": {"tags":["admin"], "summary": "Promote/demote admin (cannot demote last admin)", "responses": {"200": {"description":"ok"}}}},
    "/api/admin/users/{username}/disable-totp": {"post": {"tags":["admin"], "summary": "Force-disable 2FA + wipe recovery codes", "responses": {"204": {"description":"ok"}}}},
    "/api/admin/repos": {"get": {"tags":["admin"], "summary": "List all repos (paginated)", "responses": {"200": {"description":"repos"}}}},
    "/api/admin/activity": {"get": {"tags":["admin"], "summary": "Site-wide activity log (paginated)", "responses": {"200": {"description":"events"}}}},
    "/api/admin/maintenance": {"post": {"tags":["admin"], "summary": "Toggle maintenance mode", "responses": {"200": {"description":"ok"}}}},
    "/api/admin/audit.csv": {"get": {"tags":["admin"], "summary": "Export audit log as CSV", "responses": {"200": {"description":"csv"}}}},
    "/api/admin/site-settings": {
      "get": {"tags":["admin"], "summary": "Read site settings", "responses": {"200": {"description":"settings"}}},
      "patch": {"tags":["admin"], "summary": "Update site settings (allow_registration, site_name)", "responses": {"200": {"description":"settings"}}}
    },
    "/api/admin/test-smtp": {"post": {"tags":["admin"], "summary": "Send a test SMTP email", "responses": {"200": {"description":"sent"}}}},
    "/api/admin/test-ai": {"post": {"tags":["admin"], "summary": "Ping the AI provider with 'pong' prompt", "responses": {"200": {"description":"reply"}}}},
    "/api/admin/system/stats": {"get": {"tags":["admin"], "summary": "Live runtime stats (CPU/mem/disk/uptime)", "responses": {"200": {"description":"stats"}}}},
    "/api/admin/system/storage": {"get": {"tags":["admin"], "summary": "Top repos by disk size (cached 30s)", "responses": {"200": {"description":"sizes"}}}},
    "/api/admin/system/queues": {"get": {"tags":["admin"], "summary": "CI workers + webhook + import queue stats", "responses": {"200": {"description":"queues"}}}},
    "/api/admin/system/services": {"get": {"tags":["admin"], "summary": "Service health (HTTP/SSH/Git/DB/AI/SMTP)", "responses": {"200": {"description":"services"}}}},
    "/api/admin/system/logs": {"get": {"tags":["admin"], "summary": "Tail of structured slog ring buffer (last 500)", "responses": {"200": {"description":"lines"}}}},
    "/api/admin/system/config": {"get": {"tags":["admin"], "summary": "Redacted effective configuration", "responses": {"200": {"description":"config"}}}},
    "/api/admin/system/backups": {
      "get": {"tags":["admin"], "summary": "List backup tarballs", "responses": {"200": {"description":"files"}}},
      "post": {"tags":["admin"], "summary": "Create a backup snapshot", "responses": {"201": {"description":"file"}}}
    },
    "/api/admin/system/backups/{file}/download": {"get": {"tags":["admin"], "summary": "Stream a backup tarball", "responses": {"200": {"description":"binary"}}}},
    "/api/admin/system/backups/prune": {"post": {"tags":["admin"], "summary": "Prune old backups (keep N newest)", "responses": {"200": {"description":"removed"}}}},

    "/api/setup/status": {"get": {"summary": "Whether the instance needs first-run setup", "responses": {"200": {"description":"flag"}}}},
    "/api/setup/init": {"post": {"summary": "Create the first admin (only when zero users exist)", "responses": {"200": {"description":"user"}}}},
    "/api/setup/ssh-fingerprint": {"get": {"summary": "Public SSH host key fingerprint", "responses": {"200": {"description":"sha256+pub"}}}},
    "/api/site-settings": {"get": {"summary": "Public site settings (login/register pages)", "responses": {"200": {"description":"settings"}}}},

    "/api/auth/forgot-password": {"post": {"tags":["auth"], "summary": "Request a reset link (always 202; no enumeration)", "responses": {"202": {"description":"ok"}}}},
    "/api/auth/reset-password": {"post": {"tags":["auth"], "summary": "Consume a reset token + set new password (wipes sessions)", "responses": {"204": {"description":"ok"}}}},
    "/api/auth/verify-email": {"post": {"tags":["auth"], "summary": "Confirm an email verification token", "responses": {"204": {"description":"ok"}}}},
    "/api/auth/register": {"post": {"tags":["auth"], "summary": "Public registration (allow_registration must be on)", "responses": {"200": {"description":"user"}}}},
    "/api/auth/login/totp": {"post": {"tags":["auth"], "summary": "Step-2: redeem staging token + 6-digit or recovery code", "responses": {"200": {"description":"user"}}}},

    "/api/users/search": {"get": {"summary": "Username/email autocomplete (top 10)", "responses": {"200": {"description":"hits"}}}},

    "/api/account/email/send-verification": {"post": {"summary": "Send (or surface) email verification link", "responses": {"200": {"description":"sent or link"}}}},
    "/api/account/totp/recovery-codes": {
      "get": {"summary": "Status: unused vs total recovery codes", "responses": {"200": {"description":"counts"}}},
      "post": {"summary": "Regenerate 10 fresh recovery codes (invalidates old)", "responses": {"200": {"description":"codes"}}}
    },
    "/api/account/sessions": {"get": {"summary": "Active sessions for current user", "responses": {"200": {"description":"sessions"}}}},
    "/api/account/sessions/{prefix}": {"delete": {"summary": "Revoke a single session by id prefix", "responses": {"204": {"description":"ok"}}}},
    "/api/account/sessions/revoke-others": {"post": {"summary": "Revoke every other session (keep current)", "responses": {"200": {"description":"count"}}}},
    "/api/account/saved-replies": {
      "get": {"summary": "List saved replies", "responses": {"200": {"description":"items"}}},
      "post": {"summary": "Add saved reply", "responses": {"201": {"description":"id"}}}
    },

    "/api/orgs": {"post": {"tags":["repos"], "summary": "Create organization", "responses": {"201": {"description":"org"}}}},
    "/api/orgs/{name}": {
      "get": {"tags":["repos"], "summary": "Get org with members + repos", "responses": {"200": {"description":"org"}}},
      "patch": {"tags":["repos"], "summary": "Update org", "responses": {"200": {"description":"org"}}}
    },
    "/api/orgs/{name}/members": {"post": {"tags":["repos"], "summary": "Add or update member role", "responses": {"204": {"description":"ok"}}}},
    "/api/orgs/{name}/members/{username}": {"delete": {"tags":["repos"], "summary": "Remove member", "responses": {"204": {"description":"ok"}}}},
    "/api/my/orgs": {"get": {"tags":["repos"], "summary": "Orgs the current user belongs to", "responses": {"200": {"description":"orgs"}}}},
    "/api/repos/{owner}/{name}/transfer": {"post": {"tags":["repos"], "summary": "Transfer repo to another user or org", "responses": {"200": {"description":"repo"}}}},
    "/api/repos/{owner}/{name}/empty-state": {"get": {"tags":["repos"], "summary": "Whether repo is empty + clone URLs", "responses": {"200": {"description":"state"}}}},
    "/api/repos/{owner}/{name}/init": {"post": {"tags":["repos"], "summary": "Initialize empty repo with a first README commit", "responses": {"201": {"description":"sha"}}}},
    "/api/repos/{owner}/{name}/init-workflow": {"post": {"tags":["ci"], "summary": "Commit a starter .forge/workflow.yaml", "responses": {"201": {"description":"sha"}}}},
    "/api/repos/{owner}/{name}/webhooks/{id}/deliveries": {"get": {"tags":["repos"], "summary": "Webhook delivery history (with retry status)", "responses": {"200": {"description":"deliveries"}}}},

    "/api/repos/{owner}/{name}/ai/ask": {"post": {"tags":["ai"], "summary": "RAG-grounded Q&A over the repo's indexed files", "responses": {"200": {"description":"answer"}}}},
    "/api/repos/{owner}/{name}/ai/ask/stream": {"post": {"tags":["ai"], "summary": "SSE-streamed variant of /ai/ask", "responses": {"200": {"description":"event-stream"}}}},
    "/api/ai/commit-msg/stream": {"post": {"tags":["ai"], "summary": "SSE-streamed variant of /ai/commit-msg", "responses": {"200": {"description":"event-stream"}}}},
    "/api/ai/explain/stream": {"post": {"tags":["ai"], "summary": "SSE-streamed variant of /ai/explain", "responses": {"200": {"description":"event-stream"}}}},
    "/api/repos/{owner}/{name}/pipelines/{id}/ai-diagnose/stream": {"post": {"tags":["ai"], "summary": "SSE-streamed pipeline diagnosis", "responses": {"200": {"description":"event-stream"}}}},

    "/api/mcp/v1": {"post": {"summary": "JSON-RPC 2.0 MCP server (tools: read repo + create_issue/comment_issue/open_pr/comment_pr)", "responses": {"200": {"description":"jsonrpc"}}}},
    "/api/health": {"get": {"summary": "Health check", "responses": {"200": {"description":"ok"}}}},
    "/metrics": {"get": {"summary": "Prometheus exposition", "responses": {"200": {"description":"text/plain"}}}},
    "/api/search": {"get": {"summary": "Code search (FTS5 over indexed default-branch files)", "responses": {"200": {"description":"hits"}}}},
    "/api/search/entities": {"get": {"summary": "Repos + users name search", "responses": {"200": {"description":"hits"}}}}
  }
}`

const swaggerUIHTML = `<!doctype html>
<html><head>
<meta charset="utf-8"/><title>forged API</title>
<link rel="stylesheet" href="https://cdn.jsdelivr.net/npm/swagger-ui-dist@5/swagger-ui.css"/>
</head><body>
<div id="swagger"></div>
<script src="https://cdn.jsdelivr.net/npm/swagger-ui-dist@5/swagger-ui-bundle.js"></script>
<script>
window.onload = () => {
  SwaggerUIBundle({ url: "/api/openapi.json", dom_id: "#swagger", layout: "BaseLayout", deepLinking: true });
};
</script>
</body></html>`
