package admin

import (
	"errors"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/backup"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/sysinfo"
)

// All /api/admin/system/* routes are admin-only. Public stats live on /api/health.

func (h *Handler) SystemStats(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	out := sysinfo.Collect(h.DBPath, h.Git.RootDir(), h.AssetsDir, h.ArtifactsDir)
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) SystemStorage(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	repos := h.RepoSizeCache.Get()
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"top_repos":      repos,
		"refreshed_at":   time.Now().UTC().Format(time.RFC3339),
		"cache_ttl_secs": 30,
	})
}

func (h *Handler) SystemQueues(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	out := map[string]any{}
	if h.CI != nil {
		out["ci"] = h.CI.Stats()
	}
	// Background webhook deliveries (counts of pending/recent failures).
	if pending, recent, err := h.Store.WebhookDeliveryStats(r.Context()); err == nil {
		out["webhooks"] = map[string]any{
			"pending":       pending,
			"recent_failed": recent,
		}
	}
	// Active imports: rows in `imports` with status pending/running.
	if active, err := h.Store.ActiveImportCount(r.Context()); err == nil {
		out["imports"] = map[string]any{"active": active}
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) SystemServices(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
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
		"http_addr":    h.HTTPAddr,
		"ssh_addr":     h.SSHAddr,
		"git":          gitOK,
		"docker":       dockerOK,
		"ai_enabled":   h.AI != nil && h.AI.Enabled(),
		"ai_model":     "",
		"db_open":      h.Store != nil,
		"smtp_enabled": h.Notify != nil && h.Notify.MailerEnabled(),
	}
	if h.AI != nil && h.AI.Enabled() {
		out["ai_model"] = h.AI.Model()
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) SystemLogs(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	if h.LogBuf == nil {
		httpx.WriteJSON(w, http.StatusOK, []any{})
		return
	}
	since, _ := strconv.ParseUint(r.URL.Query().Get("since"), 10, 64)
	if since > 0 {
		httpx.WriteJSON(w, http.StatusOK, h.LogBuf.Since(since))
		return
	}
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	if limit <= 0 || limit > 500 {
		limit = 200
	}
	httpx.WriteJSON(w, http.StatusOK, h.LogBuf.Tail(limit))
}

func (h *Handler) SystemConfig(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	// Redacted view: never expose the internal token, secret key, AI api key, smtp pw.
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"data_dir":         h.DataDir,
		"db_path":          h.DBPath,
		"repos_dir":        h.Git.RootDir(),
		"artifacts_dir":    h.ArtifactsDir,
		"assets_dir":       h.AssetsDir,
		"backups_dir":      h.BackupsDir,
		"http_addr":        h.HTTPAddr,
		"ssh_addr":         h.SSHAddr,
		"rate_limit_rps":   h.RateLimitRPS,
		"rate_limit_burst": h.RateLimitBurst,
		"internal_url":     h.InternalURL,
		// secrets — boolean presence only
		"internal_token_set": h.InternalToken != "",
		"secret_key_set":     len(h.SecretKey) > 0,
		"ai_configured":      h.AI != nil && h.AI.Enabled(),
		"smtp_configured":    h.Notify != nil && h.Notify.MailerEnabled(),
	})
}

// Backup endpoints — all admin-only.

func (h *Handler) SystemBackupList(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	verify := r.URL.Query().Get("verify") == "1"
	files, err := backup.ListWithPassphrase(h.BackupsDir, verify, h.BackupPass)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if files == nil {
		files = []backup.File{}
	}
	httpx.WriteJSON(w, http.StatusOK, files)
}

func (h *Handler) SystemBackupCreate(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	if h.BackupsDir == "" || h.DataDir == "" {
		httpx.WriteError(w, http.StatusInternalServerError, "backups_dir not configured")
		return
	}
	create := h.CreateBackup
	if create == nil {
		create = (backup.Snapshotter{DataDir: h.DataDir, BackupsDir: h.BackupsDir, Passphrase: h.BackupPass}).Create
	}
	path, err := create(r.Context())
	if err != nil {
		if errors.Is(err, backup.ErrBackupInProgress) {
			httpx.WriteError(w, http.StatusConflict, err.Error())
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	fi, err := os.Stat(path)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "backup.create", "system", 0, filepath.Base(path),
		map[string]any{"bytes": fi.Size(), "encrypted": h.BackupPass != ""})
	httpx.WriteJSON(w, http.StatusCreated, backup.File{
		Name:      filepath.Base(path),
		Bytes:     fi.Size(),
		CreatedAt: fi.ModTime().UTC(),
		Encrypted: h.BackupPass != "",
		Healthy:   true,
	})
}

func (h *Handler) SystemBackupDelete(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	name := chi.URLParam(r, "file")
	if err := backup.SafeName(name); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	if err := os.Remove(filepath.Join(h.BackupsDir, name)); err != nil {
		if os.IsNotExist(err) {
			httpx.WriteError(w, http.StatusNotFound, "not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "backup.delete", "system", 0, name, nil)
	w.WriteHeader(http.StatusNoContent)
}

// SystemBackupDownload streams a backup archive to the admin so they
// can pull it off the server without needing shell access.
func (h *Handler) SystemBackupDownload(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	name := chi.URLParam(r, "file")
	if err := backup.SafeName(name); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	path := filepath.Join(h.BackupsDir, name)
	fi, err := os.Stat(path)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "not found")
		return
	}
	w.Header().Set("Content-Type", "application/gzip")
	w.Header().Set("Content-Length", strconv.FormatInt(fi.Size(), 10))
	w.Header().Set("Content-Disposition", `attachment; filename="`+name+`"`)
	http.ServeFile(w, r, path)
}

// SystemBackupPrune lets the admin trigger retention cleanup on demand.
func (h *Handler) SystemBackupPrune(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	keep, _ := strconv.Atoi(r.URL.Query().Get("keep"))
	if keep <= 0 {
		keep = 7
	}
	removed, err := backup.Prune(h.BackupsDir, keep)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if removed == nil {
		removed = []string{}
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"removed": removed, "kept": keep})
}
