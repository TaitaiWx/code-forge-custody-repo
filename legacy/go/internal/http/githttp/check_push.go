package githttp

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"mime"
	"net/http"
	"strconv"
	"strings"
	"unicode/utf8"

	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// /internal/check-push is called by the per-repo `pre-receive` hook.
// Authenticates via shared X-Forged-Internal-Token header.
type checkPushReq struct {
	RepoID int64  `json:"repo_id"`
	Old    string `json:"old"`
	New    string `json:"new"`
	Ref    string `json:"ref"`
	Pusher string `json:"pusher"`
}

const zeroSHA = "0000000000000000000000000000000000000000"

func (h *Handler) CheckPush(w http.ResponseWriter, r *http.Request) {
	if h.InternalToken == "" || r.Header.Get("X-Forged-Internal-Token") != h.InternalToken {
		http.Error(w, "unauthorized", http.StatusUnauthorized)
		return
	}
	req, err := decodeCheckPushReq(w, r)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	repo, err := h.Store.GetRepoByID(r.Context(), req.RepoID)
	if err != nil {
		http.Error(w, "lookup repo: "+err.Error(), http.StatusInternalServerError)
		return
	}
	updatesRef := strings.Trim(req.New, "0") != ""
	if updatesRef && r.Header.Get("X-Forged-Scan-Push") != "1" {
		mode, err := h.Store.RepoSecretProtection(r.Context(), repo.ID)
		if err != nil {
			http.Error(w, "could not check secret protection", http.StatusServiceUnavailable)
			return
		}
		if mode != store.SecretProtectionDisabled {
			http.Error(w, "secret protection policy changed; retry the push", http.StatusConflict)
			return
		}
	}
	if name, isTag := strings.CutPrefix(req.Ref, "refs/tags/"); isTag {
		if !h.authorizeTagPush(w, r, repo, req, name) {
			return
		}
	}
	if updatesRef && r.Header.Get("X-Forged-Check-Storage") != "skip" {
		if err := h.CheckRepoGitStorage(r.Context(), repo.ID, h.Git.Path(repo.OwnerUsername, repo.Name)); err != nil {
			if !httpx.WriteStorageError(w, err) {
				http.Error(w, "could not check repository storage", http.StatusServiceUnavailable)
			}
			return
		}
	}
	branch := strings.TrimPrefix(req.Ref, "refs/heads/")
	if branch == req.Ref {
		w.WriteHeader(http.StatusOK)
		return
	}
	if err := h.CheckMergeQueueRequired(r.Context(), req.RepoID, branch); err != nil {
		if errors.Is(err, httpx.ErrMergeQueueRequired) {
			http.Error(w, err.Error(), http.StatusForbidden)
		} else {
			http.Error(w, "could not check merge queue settings", http.StatusServiceUnavailable)
		}
		return
	}
	if err := h.CheckOrgBranchWrite(r.Context(), repo, branch, req.Pusher, req.Old == zeroSHA && updatesRef); err != nil {
		if errors.Is(err, httpx.ErrOrgApprovalRequired) {
			http.Error(w, err.Error(), http.StatusForbidden)
		} else {
			http.Error(w, "could not check organization approval policy", http.StatusServiceUnavailable)
		}
		return
	}

	prot, err := h.Store.MatchProtection(r.Context(), req.RepoID, branch)
	if err != nil {
		http.Error(w, "lookup protection: "+err.Error(), http.StatusInternalServerError)
		return
	}
	if prot == nil {
		w.WriteHeader(http.StatusOK)
		return
	}

	if (prot.BlockDeletion || prot.RequireCodeownerReview) && req.New == zeroSHA && req.Old != zeroSHA {
		http.Error(w, "branch '"+branch+"' is protected: deletion not allowed", http.StatusForbidden)
		return
	}
	if prot.BlockForcePush && req.Old != zeroSHA && req.New != zeroSHA {
		ff, _ := h.Git.IsFastForward(repo.OwnerUsername, repo.Name, req.New, req.Old)
		if !ff {
			http.Error(w, "branch '"+branch+"' is protected: force-push not allowed", http.StatusForbidden)
			return
		}
	}
	// require_pr: direct push (i.e. anything via receive-pack) is blocked.
	// PR merge bypasses this because it updates the ref via the git wrapper directly,
	// not via receive-pack.
	if (prot.RequirePR || prot.RequireCodeownerReview) && req.New != zeroSHA {
		http.Error(w, "branch '"+branch+"' is protected: open a pull request to merge changes", http.StatusForbidden)
		return
	}
	w.WriteHeader(http.StatusOK)
}

func (h *Handler) authorizeTagPush(w http.ResponseWriter, r *http.Request, repo *store.Repo, req checkPushReq, name string) bool {
	ctx := r.Context()
	access, err := h.Store.TagProtectionFor(ctx, repo.ID, name)
	if err != nil {
		http.Error(w, "could not check tag protection", http.StatusServiceUnavailable)
		return false
	}
	if access == "" {
		return true
	}
	if strings.Trim(req.New, "0") == "" {
		http.Error(w, "protected tag "+name+" must be deleted from Forge", http.StatusForbidden)
		return false
	}
	if strings.Trim(req.Old, "0") != "" {
		http.Error(w, "protected tag "+name+" cannot be moved", http.StatusForbidden)
		return false
	}
	if req.Pusher != "" {
		user, err := h.Store.GetUserByUsername(ctx, req.Pusher)
		if err != nil && !errors.Is(err, store.ErrNotFound) {
			http.Error(w, "could not verify tag publisher", http.StatusServiceUnavailable)
			return false
		}
		if err == nil && !user.Deleted && h.Store.CanWrite(ctx, repo, user.ID, user.IsAdmin) &&
			access.AllowsWriter(h.Store.CanAdminRepoCtx(ctx, repo, user.ID, user.IsAdmin)) {
			return true
		}
	}
	http.Error(w, "creation of protected tag "+name+" is restricted", http.StatusForbidden)
	return false
}

// maxCheckPushBody bounds the hook payload; a real one is well under 1 KiB.
const maxCheckPushBody = 64 << 10

// decodeCheckPushReq reads a check-push request. The pre-receive hook (see
// git.PreReceiveHookScript) sends text/plain "key=value" lines so ref names
// never pass through shell-side JSON construction; JSON bodies are still
// accepted for programmatic callers that encode properly on their side.
func decodeCheckPushReq(w http.ResponseWriter, r *http.Request) (checkPushReq, error) {
	body := http.MaxBytesReader(w, r.Body, maxCheckPushBody)
	mt, _, _ := mime.ParseMediaType(r.Header.Get("Content-Type"))
	if mt == "text/plain" {
		raw, err := io.ReadAll(body)
		if err != nil {
			return checkPushReq{}, fmt.Errorf("read body: %w", err)
		}
		return parseCheckPushLines(string(raw))
	}
	var req checkPushReq
	if err := json.NewDecoder(body).Decode(&req); err != nil {
		return checkPushReq{}, errors.New("invalid json")
	}
	return req, nil
}

// parseCheckPushLines decodes the hook's newline-delimited "key=value" body.
// Values are taken verbatim (everything after the first '='), so quotes,
// backslashes, braces and unicode in ref names round-trip exactly. Unknown
// keys are ignored; duplicate or missing required keys are rejected so a
// crafted value can never smuggle in or override another field.
func parseCheckPushLines(body string) (checkPushReq, error) {
	var req checkPushReq
	if !utf8.ValidString(body) {
		return req, errors.New("body is not valid utf-8")
	}
	seen := map[string]bool{}
	for _, line := range strings.Split(strings.TrimSuffix(body, "\n"), "\n") {
		key, val, ok := strings.Cut(line, "=")
		if !ok {
			return req, fmt.Errorf("malformed line %q", line)
		}
		if seen[key] {
			return req, fmt.Errorf("duplicate field %q", key)
		}
		seen[key] = true
		switch key {
		case "repo_id":
			id, err := strconv.ParseInt(val, 10, 64)
			if err != nil {
				return req, fmt.Errorf("invalid repo_id %q", val)
			}
			req.RepoID = id
		case "old":
			req.Old = val
		case "new":
			req.New = val
		case "ref":
			req.Ref = val
		case "pusher":
			req.Pusher = val
		}
	}
	for _, k := range []string{"repo_id", "old", "new", "ref"} {
		if !seen[k] {
			return req, fmt.Errorf("missing field %q", k)
		}
	}
	return req, nil
}
