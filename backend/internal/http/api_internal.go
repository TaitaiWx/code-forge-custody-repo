package http

import (
	"encoding/json"
	"net/http"
	"os"
	"path/filepath"
	"strings"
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
	if h.internalToken == "" || r.Header.Get("X-Forged-Internal-Token") != h.internalToken {
		http.Error(w, "unauthorized", http.StatusUnauthorized)
		return
	}
	var req checkPushReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		http.Error(w, "invalid json", http.StatusBadRequest)
		return
	}
	branch := strings.TrimPrefix(req.Ref, "refs/heads/")
	if branch == req.Ref {
		// not a branch (tag, etc.) — allow.
		w.WriteHeader(http.StatusOK)
		return
	}

	repo, err := h.store.GetRepoByID(r.Context(), req.RepoID)
	if err != nil {
		http.Error(w, "lookup repo: "+err.Error(), http.StatusInternalServerError)
		return
	}
	// Round 24: quota check runs on every push, not just protected branches.
	// Use a fresh on-disk size for THIS repo (the cached size is updated by
	// the periodic worker — too slow for live enforcement) plus the cached
	// size of the user's other repos.
	if owner, err := h.store.GetUserByID(r.Context(), repo.OwnerID); err == nil {
		_, limit, _ := h.store.UserQuotaUsage(r.Context(), owner.ID)
		if limit > 0 {
			fresh := dirSizeBytes(h.git.Path(repo.OwnerUsername, repo.Name))
			// Update the cache so the next quota check + the UI is current.
			_ = h.store.UpdateRepoSize(r.Context(), repo.ID, fresh)
			used, _, _ := h.store.UserQuotaUsage(r.Context(), owner.ID)
			if used > limit*105/100 {
				http.Error(w, "disk quota exceeded for "+owner.Username+
					" — free space or ask admin to raise FORGED_USER_QUOTA",
					http.StatusForbidden)
				return
			}
		}
	}

	prot, err := h.store.MatchProtection(r.Context(), req.RepoID, branch)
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
		ff, _ := h.git.IsFastForward(repo.OwnerUsername, repo.Name, req.New, req.Old)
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
