package http

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"mime"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"unicode/utf8"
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

func (h *Handler) handleCheckPush(w http.ResponseWriter, r *http.Request) {
	if h.InternalToken == "" || r.Header.Get("X-Forged-Internal-Token") != h.InternalToken {
		http.Error(w, "unauthorized", http.StatusUnauthorized)
		return
	}
	req, err := decodeCheckPushReq(w, r)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	branch := strings.TrimPrefix(req.Ref, "refs/heads/")
	if branch == req.Ref {
		// not a branch (tag, etc.) — allow.
		w.WriteHeader(http.StatusOK)
		return
	}

	repo, err := h.Store.GetRepoByID(r.Context(), req.RepoID)
	if err != nil {
		http.Error(w, "lookup repo: "+err.Error(), http.StatusInternalServerError)
		return
	}
	// Round 24: quota check runs on every push, not just protected branches.
	// Use a fresh on-disk size for THIS repo (the cached size is updated by
	// the periodic worker — too slow for live enforcement) plus the cached
	// size of the user's other repos.
	if owner, err := h.Store.GetUserByID(r.Context(), repo.OwnerID); err == nil {
		_, limit, _ := h.Store.UserQuotaUsage(r.Context(), owner.ID)
		if limit > 0 {
			fresh := dirSizeBytes(h.Git.Path(repo.OwnerUsername, repo.Name))
			// Update the cache so the next quota check + the UI is current.
			_ = h.Store.UpdateRepoSize(r.Context(), repo.ID, fresh)
			used, _, _ := h.Store.UserQuotaUsage(r.Context(), owner.ID)
			if used > limit*105/100 {
				http.Error(w, "disk quota exceeded for "+owner.Username+
					" — free space or ask admin to raise FORGED_USER_QUOTA",
					http.StatusForbidden)
				return
			}
		}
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

	if prot.BlockDeletion && req.New == zeroSHA && req.Old != zeroSHA {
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
	if prot.RequirePR && req.New != zeroSHA {
		http.Error(w, "branch '"+branch+"' is protected: open a pull request to merge changes", http.StatusForbidden)
		return
	}
	w.WriteHeader(http.StatusOK)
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

// dirSizeBytes walks a directory and sums file sizes. Bounded by walk speed;
// for typical bare git repos this is single-digit ms.
func dirSizeBytes(root string) int64 {
	var sum int64
	_ = filepath.Walk(root, func(_ string, info os.FileInfo, err error) error {
		if err != nil {
			return nil
		}
		if !info.IsDir() {
			sum += info.Size()
		}
		return nil
	})
	return sum
}
