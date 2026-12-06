package githttp

import (
	"bytes"
	"compress/gzip"
	"context"
	"fmt"
	"io"
	"net/http"
	"os"
	"os/exec"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"
	"github.com/go-git/go-git/v5/plumbing/format/pktline"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// authorizeGit handles cookie/PAT auth (or anonymous read on public repos).
func (h *Handler) authorizeGit(w http.ResponseWriter, r *http.Request, requireWrite bool) (*store.User, *store.Repo, bool) {
	owner := httpx.RepoOwnerParam(r)
	if owner == "" {
		http.Error(w, "repo not found", http.StatusNotFound)
		return nil, nil, false
	}
	name := chi.URLParam(r, "name")
	repo, err := h.Store.GetRepo(r.Context(), owner, name)
	// Soft-deleted repos 404 everywhere except the admin trash/restore flow.
	// This gate covers smart-HTTP clone/fetch/push, LFS and source archives,
	// all of which authorize through here (SSH mirrors it in internal/ssh).
	if err != nil || h.Store.IsRepoDeleted(r.Context(), repo.ID) {
		http.Error(w, "repo not found", http.StatusNotFound)
		return nil, nil, false
	}

	user := auth.FromContext(r.Context())
	if user == nil {
		if u, p, ok := r.BasicAuth(); ok {
			authedUser, err := h.Auth.VerifyBasic(r.Context(), u, p)
			if err == nil {
				user = authedUser
			}
		}
	}

	uid := int64(0)
	isAdmin := false
	if user != nil {
		uid = user.ID
		isAdmin = user.IsAdmin
	}
	if requireWrite {
		if user == nil {
			w.Header().Set("WWW-Authenticate", `Basic realm="forged"`)
			http.Error(w, "unauthorized", http.StatusUnauthorized)
			return nil, nil, false
		}
		if !h.Store.CanWrite(r.Context(), repo, uid, isAdmin) {
			http.Error(w, "forbidden", http.StatusForbidden)
			return nil, nil, false
		}
	} else {
		if !h.Store.CanRead(r.Context(), repo, uid, isAdmin) {
			if user == nil {
				w.Header().Set("WWW-Authenticate", `Basic realm="forged"`)
				http.Error(w, "unauthorized", http.StatusUnauthorized)
				return nil, nil, false
			}
			http.Error(w, "forbidden", http.StatusForbidden)
			return nil, nil, false
		}
	}
	return user, repo, true
}

// GitInfoRefs serves GET /<owner>/<name>.git/info/refs?service=...
// Implementation: shell out to `git <verb> --stateless-rpc --advertise-refs <path>`
// (identical to git-http-backend's behavior). Uses go-git only for browsing.
func (h *Handler) GitInfoRefs(w http.ResponseWriter, r *http.Request) {
	service := r.URL.Query().Get("service")
	if service != "git-upload-pack" && service != "git-receive-pack" {
		http.Error(w, "unsupported service", http.StatusBadRequest)
		return
	}
	requireWrite := service == "git-receive-pack"
	_, repo, ok := h.authorizeGit(w, r, requireWrite)
	if !ok {
		return
	}
	repoPath := h.Git.Path(repo.OwnerUsername, repo.Name)
	verb := strings.TrimPrefix(service, "git-")

	cmd := exec.CommandContext(r.Context(), "git", "-c", gitsvc.JournalRefConfig, "-c", gitsvc.ForkRefReceiveConfig, verb, "--stateless-rpc", "--advertise-refs", repoPath)
	var stdout bytes.Buffer
	cmd.Stdout = &stdout
	if err := cmd.Run(); err != nil {
		http.Error(w, "git "+verb+" failed: "+err.Error(), http.StatusInternalServerError)
		return
	}

	w.Header().Set("Content-Type", fmt.Sprintf("application/x-%s-advertisement", service))
	w.Header().Set("Cache-Control", "no-cache")
	enc := pktline.NewEncoder(w)
	if err := enc.Encodef("# service=%s\n", service); err != nil {
		return
	}
	if err := enc.Flush(); err != nil {
		return
	}
	_, _ = w.Write(stdout.Bytes())
}

func (h *Handler) GitUploadPack(w http.ResponseWriter, r *http.Request) {
	_, repo, ok := h.authorizeGit(w, r, false)
	if !ok {
		return
	}
	body, err := decodeBody(r)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	defer body.Close()
	w.Header().Set("Content-Type", "application/x-git-upload-pack-result")
	w.Header().Set("Cache-Control", "no-cache")

	repoPath := h.Git.Path(repo.OwnerUsername, repo.Name)
	cmd := exec.CommandContext(r.Context(), "git", "-c", gitsvc.JournalRefConfig, "upload-pack", "--stateless-rpc", repoPath)
	cmd.Stdin = body
	cmd.Stdout = w
	cmd.Stderr = io.Discard
	_ = cmd.Run()
}

func (h *Handler) GitReceivePack(w http.ResponseWriter, r *http.Request) {
	pusher, repo, ok := h.authorizeGit(w, r, true)
	if !ok {
		return
	}
	ctx := r.Context()
	locationLock, err := h.Git.LockRepositoryLocation(ctx, repo.ID, false)
	if err != nil {
		http.Error(w, "could not lock repository location", http.StatusServiceUnavailable)
		return
	}
	defer locationLock.Close()
	current, err := h.Store.GetActiveRepoByID(ctx, repo.ID)
	if err != nil || current.OwnerUsername != repo.OwnerUsername || current.Name != repo.Name {
		http.Error(w, "repository moved or is no longer available", http.StatusConflict)
		return
	}
	repo = current
	pusher, err = h.Store.GetActiveUserByID(ctx, pusher.ID)
	if err != nil || !h.Store.CanWrite(ctx, repo, pusher.ID, pusher.IsAdmin) {
		http.Error(w, "forbidden", http.StatusForbidden)
		return
	}
	if repo.IsArchived {
		http.Error(w, "repo is archived (read-only)", http.StatusForbidden)
		return
	}
	repoPath := h.Git.Path(repo.OwnerUsername, repo.Name)
	approvalLock, err := h.LockRepositoryApprovals(r.Context(), repo.ID)
	if err != nil {
		http.Error(w, "could not lock organization approval policy", http.StatusServiceUnavailable)
		return
	}
	if approvalLock != nil {
		defer approvalLock.Close()
	}
	mode, err := h.Store.RepoSecretProtection(r.Context(), repo.ID)
	if err != nil {
		http.Error(w, "could not load push protection", http.StatusServiceUnavailable)
		return
	}
	scanPush := "0"
	ensureHook := gitsvc.EnsurePreReceiveHook
	if mode != store.SecretProtectionDisabled {
		scanPush = "1"
		ensureHook = gitsvc.EnsureManagedPreReceiveHook
	} else {
		required, err := h.Store.RequiresCodeownerProtection(r.Context(), repo.ID)
		if err == nil && !required && approvalLock != nil {
			required, err = h.Store.RepoHasGroupApprovalRules(r.Context(), repo.ID, false)
		}
		if err != nil {
			http.Error(w, "could not load push protection", http.StatusServiceUnavailable)
			return
		}
		if required {
			ensureHook = gitsvc.EnsureManagedPreReceiveHook
		}
	}
	if err := ensureHook(repoPath); err != nil {
		http.Error(w, "push policy hook unavailable", http.StatusServiceUnavailable)
		return
	}
	var before map[string]string
	if h.PushJournal != nil {
		if err := gitsvc.EnsureReferenceTransactionHook(repoPath); err != nil {
			http.Error(w, "push journal hook unavailable", http.StatusServiceUnavailable)
			return
		}
	} else {
		before, _ = h.Git.Snapshot(repo.OwnerUsername, repo.Name)
	}
	body, err := decodeBody(r)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	defer body.Close()
	w.Header().Set("Content-Type", "application/x-git-receive-pack-result")
	w.Header().Set("Cache-Control", "no-cache")

	cmd := exec.CommandContext(r.Context(), "git", "-c", gitsvc.JournalRefConfig, "-c", gitsvc.ForkRefReceiveConfig, "-c", "core.hooksPath=hooks", "receive-pack", "--stateless-rpc", repoPath)
	cmd.Stdin = body
	cmd.Stdout = w
	cmd.Stderr = io.Discard
	pusherName := ""
	if pusher != nil {
		pusherName = pusher.Username
	}
	cmd.Env = append(os.Environ(),
		"FORGED_INTERNAL_URL="+h.InternalURL,
		"FORGED_INTERNAL_TOKEN="+h.InternalToken,
		"FORGED_REPO_ID="+strconvI64(repo.ID),
		"FORGED_PUSHER="+pusherName,
		"FORGED_SCAN_PUSH="+scanPush,
	)
	cmd.Env = append(cmd.Env, h.PushJournal.ReceiveEnvironment()...)
	_ = cmd.Run()
	if h.PushJournal != nil {
		return
	}

	go func() {
		after, err := h.Git.Snapshot(repo.OwnerUsername, repo.Name)
		if err != nil {
			return
		}
		h.RunPushHook(context.Background(), repo, before, after, pusherName)
	}()
}

func strconvI64(n int64) string {
	return strconv.FormatInt(n, 10)
}

// decodeBody handles gzip-compressed request bodies (clients send these for receive-pack).
func decodeBody(r *http.Request) (io.ReadCloser, error) {
	if strings.EqualFold(r.Header.Get("Content-Encoding"), "gzip") {
		gz, err := gzip.NewReader(r.Body)
		if err != nil {
			return nil, fmt.Errorf("gzip body: %w", err)
		}
		return readCloser{Reader: gz, closer: closeBoth(gz, r.Body)}, nil
	}
	return r.Body, nil
}

type readCloser struct {
	io.Reader
	closer func() error
}

func (rc readCloser) Close() error { return rc.closer() }

func closeBoth(a, b io.Closer) func() error {
	return func() error {
		_ = a.Close()
		return b.Close()
	}
}
