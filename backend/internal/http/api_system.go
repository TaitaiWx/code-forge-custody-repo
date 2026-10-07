package http

import (
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/backup"
	"github.com/fengwenxuan/forged/internal/sysinfo"
)

// All /api/admin/system/* routes are admin-only. Public stats live on /api/health.

func (h *Handler) handleSystemStats(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	out := sysinfo.Collect(h.dbPath, h.git.RootDir(), h.assetsDir, h.artifactsDir)
	writeJSON(w, http.StatusOK, out)
}

func (h *Handler) handleSystemStorage(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	repos := h.repoSizeCache.Get()
	writeJSON(w, http.StatusOK, map[string]any{
		"top_repos":      repos,
		"refreshed_at":   time.Now().UTC().Format(time.RFC3339),
		"cache_ttl_secs": 30,
	})
}

func (h *Handler) handleSystemQueues(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	out := map[string]any{}
	if h.ci != nil {
		out["ci"] = h.ci.Stats()
	}
	// Background webhook deliveries (counts of pending/recent failures).
	if pending, recent, err := h.store.WebhookDeliveryStats(r.Context()); err == nil {
		out["webhooks"] = map[string]any{
			"pending":       pending,
			"recent_failed": recent,
		}
	}
	// Active imports: rows in `imports` with status pending/running.
	if active, err := h.store.ActiveImportCount(r.Context()); err == nil {
		out["imports"] = map[string]any{"active": active}
	}
	writeJSON(w, http.StatusOK, out)
}

func (h *Handler) handleSystemServices(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	gitOK := false
	if path, err := exec.LookPath("git"); err == nil && path != "" {
		gitOK = true
	}
	dockerOK := false
	if path, err := exec.LookPath("docker"); err == nil && path != "" {
		dockerOK = true
	}
	out := map[string]any{
		"http_addr":    h.httpAddr,
		"ssh_addr":     h.sshAddr,
		"git":          gitOK,
		"docker":       dockerOK,
		"ai_enabled":   h.ai != nil && h.ai.Enabled(),
		"ai_model":     "",
		"db_open":      h.store != nil,
		"smtp_enabled": h.notify != nil && h.notify.MailerEnabled(),
	}
	if h.ai != nil && h.ai.Enabled() {
		out["ai_model"] = h.ai.Model()
	}
	writeJSON(w, http.StatusOK, out)
}

func (h *Handler) handleSystemLogs(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	if h.logBuf == nil {
		writeJSON(w, http.StatusOK, []any{})
		return
	}
	since, _ := strconv.ParseUint(r.URL.Query().Get("since"), 10, 64)
	if since > 0 {
		writeJSON(w, http.StatusOK, h.logBuf.Since(since))
		return
	}
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	if limit <= 0 || limit > 500 {
		limit = 200
	}
	writeJSON(w, http.StatusOK, h.logBuf.Tail(limit))
}

func (h *Handler) handleSystemConfig(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	// Redacted view: never expose the internal token, secret key, AI api key, smtp pw.
	writeJSON(w, http.StatusOK, map[string]any{
		"data_dir":         h.dataDir,
		"db_path":          h.dbPath,
		"repos_dir":        h.git.RootDir(),
		"artifacts_dir":    h.artifactsDir,
		"assets_dir":       h.assetsDir,
		"backups_dir":      h.backupsDir,
		"http_addr":        h.httpAddr,
		"ssh_addr":         h.sshAddr,
		"rate_limit_rps":   h.rateLimitRPS,
		"rate_limit_burst": h.rateLimitBurst,
		"internal_url":     h.internalURL,
		// secrets — boolean presence only
		"internal_token_set": h.internalToken != "",
		"secret_key_set":     len(h.secretKey) > 0,
		"ai_configured":      h.ai != nil && h.ai.Enabled(),
		"smtp_configured":    h.notify != nil && h.notify.MailerEnabled(),
	})
}

// Backup endpoints — all admin-only.

func (h *Handler) handleSystemBackupList(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	verify := r.URL.Query().Get("verify") == "1"
	files, err := backup.ListWithPassphrase(h.backupsDir, verify, h.backupPass)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if files == nil {
		files = []backup.File{}
	}
	writeJSON(w, http.StatusOK, files)
}

func (h *Handler) handleSystemBackupCreate(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	if h.backupsDir == "" || h.dataDir == "" {
		writeError(w, http.StatusInternalServerError, "backups_dir not configured")
		return
	}
	path, err := backup.CreateEncrypted(r.Context(), h.dataDir, h.backupsDir, h.backupPass)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	fi, err := os.Stat(path)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.audit(r, "backup.create", "system", 0, filepath.Base(path),
		map[string]any{"bytes": fi.Size(), "encrypted": h.backupPass != ""})
	writeJSON(w, http.StatusCreated, backup.File{
		Name:      filepath.Base(path),
		Bytes:     fi.Size(),
		CreatedAt: fi.ModTime().UTC(),
		Healthy:   true,
	})
}

func (h *Handler) handleSystemBackupDelete(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	name := chi.URLParam(r, "file")
	if err := backup.SafeName(name); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	if err := os.Remove(filepath.Join(h.backupsDir, name)); err != nil {
		if os.IsNotExist(err) {
			writeError(w, http.StatusNotFound, "not found")
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.audit(r, "backup.delete", "system", 0, name, nil)
	w.WriteHeader(http.StatusNoContent)
}

// handleSystemBackupDownload streams a backup archive to the admin so they
// can pull it off the server without needing shell access.
func (h *Handler) handleSystemBackupDownload(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	name := chi.URLParam(r, "file")
	if err := backup.SafeName(name); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	path := filepath.Join(h.backupsDir, name)
	fi, err := os.Stat(path)
	if err != nil {
		writeError(w, http.StatusNotFound, "not found")
		return
	}
	w.Header().Set("Content-Type", "application/gzip")
	w.Header().Set("Content-Length", strconv.FormatInt(fi.Size(), 10))
	w.Header().Set("Content-Disposition", `attachment; filename="`+name+`"`)
	http.ServeFile(w, r, path)
}

// handleSystemBackupPrune lets the admin trigger retention cleanup on demand.
func (h *Handler) handleSystemBackupPrune(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	keep, _ := strconv.Atoi(r.URL.Query().Get("keep"))
	if keep <= 0 {
		keep = 7
	}
	removed, err := backup.Prune(h.backupsDir, keep)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if removed == nil {
		removed = []string{}
	}
	writeJSON(w, http.StatusOK, map[string]any{"removed": removed, "kept": keep})
}

// stale time import — keep so nothing else in file breaks if we re-add later.
var _ = time.Second
