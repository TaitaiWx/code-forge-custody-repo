package httpx

import (
	"context"
	"log/slog"
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/spdx"
	"github.com/fengwenxuan/forged/internal/store"
)

// DetectLicenseAt is the shared detector used by both the manual endpoint and
// the push hook. Returns (spdx, path, content). All empty if no LICENSE.
func (h *Server) DetectLicenseAt(repo *store.Repo, ref string) (string, string, []byte) {
	if ref == "" {
		ref = repo.DefaultBranch
	}
	path, body, err := h.Git.FindLicenseFile(repo.OwnerUsername, repo.Name, ref)
	if err != nil || path == "" {
		return "", "", nil
	}
	return spdx.Detect(body), path, body
}

func (h *Server) RefreshContributorsForRepo(r *http.Request, repo *store.Repo) error {
	if empty, _ := h.Git.IsEmpty(repo.OwnerUsername, repo.Name); empty {
		return nil
	}
	agg, err := h.Git.AggregateContributors(repo.OwnerUsername, repo.Name, repo.DefaultBranch, 50000)
	if err != nil {
		return err
	}
	rows := make([]store.Contributor, 0, len(agg))
	for _, a := range agg {
		rows = append(rows, store.Contributor{
			Email:    a.Email,
			Name:     a.Name,
			Commits:  a.Commits,
			LastSeen: a.LastSeen,
		})
	}
	return h.Store.ReplaceContributors(r.Context(), repo.ID, rows)
}

// =============================================================================
// Push-hook refresh: re-detect license + recompute contributors after each
// push. Called by the existing push hook chain (see githttp/smart_http.go / ssh server).
// =============================================================================

// RefreshAfterPush is exported so the push-hook closures in cmd/forged/servers.go
// (HTTP smart-protocol + SSH) can call it without import cycles.
func (h *Server) RefreshAfterPush(repoID int64) {
	repo, err := h.Store.GetRepoByID(contextBackground(), repoID)
	if err != nil {
		return
	}
	if empty, _ := h.Git.IsEmpty(repo.OwnerUsername, repo.Name); empty {
		return
	}
	// License
	spdxID, path, _ := h.DetectLicenseAt(repo, repo.DefaultBranch)
	_ = h.Store.SetRepoLicense(contextBackground(), repo.ID, spdxID, path)
	// Contributors (best-effort, bounded by AggregateContributors cap)
	if agg, err := h.Git.AggregateContributors(repo.OwnerUsername, repo.Name, repo.DefaultBranch, 50000); err == nil {
		rows := make([]store.Contributor, 0, len(agg))
		for _, a := range agg {
			rows = append(rows, store.Contributor{
				Email: a.Email, Name: a.Name, Commits: a.Commits, LastSeen: a.LastSeen,
			})
		}
		_ = h.Store.ReplaceContributors(contextBackground(), repo.ID, rows)
	}
}

func contextBackground() context.Context { return context.Background() }

// RunPushHook diffs before/after ref snapshots, emits push webhook events,
// triggers CI, indexes default-branch contents for code search, and records
// activity for the feed.
func (h *Server) RunPushHook(ctx context.Context, repo *store.Repo, before, after map[string]string, pusherUsername string) {
	// Resolve actor ID for activity log (if pusher is known).
	actorID := int64(0)
	if pusherUsername != "" {
		if u, err := h.Store.GetUserByUsername(ctx, pusherUsername); err == nil {
			actorID = u.ID
		}
	}

	for ref, newSHA := range after {
		oldSHA := before[ref]
		if oldSHA == newSHA {
			continue
		}
		payload := map[string]any{
			"ref":     ref,
			"old_sha": oldSHA,
			"new_sha": newSHA,
			"pusher":  pusherUsername,
			"repo":    map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
		}
		go h.Events.Emit(context.Background(), repo.ID, "push", payload)
		h.Store.RecordActivity(ctx, repo.ID, actorID, "push", payload)

		if h.CI != nil && len(newSHA) == 40 && newSHA != "0000000000000000000000000000000000000000" {
			pid, err := h.CI.TriggerPush(context.Background(), repo, ref, newSHA)
			if err != nil {
				slog.Warn("ci: trigger failed", "repo", repo.OwnerUsername+"/"+repo.Name, "err", err)
			} else if pid > 0 {
				slog.Info("ci: pipeline queued", "repo", repo.OwnerUsername+"/"+repo.Name, "ref", ref, "pipeline", pid)
			}
		}

		// If this push touches the default branch, refresh the search index +
		// the cached license/contributor metadata.
		branch := strings.TrimPrefix(ref, "refs/heads/")
		if branch == repo.DefaultBranch && newSHA != "0000000000000000000000000000000000000000" {
			go h.reindex(repo, branch, newSHA)
			go h.RefreshAfterPush(repo.ID)
		}
		// Round 24: queue an async git-fsck so corruption is caught immediately.
		if h.Storage != nil && newSHA != "0000000000000000000000000000000000000000" {
			h.Storage.QueueFsck(repo.ID)
		}
	}
	for ref, oldSHA := range before {
		if _, still := after[ref]; still {
			continue
		}
		payload := map[string]any{
			"ref":     ref,
			"old_sha": oldSHA,
			"new_sha": "0000000000000000000000000000000000000000",
			"pusher":  pusherUsername,
			"deleted": true,
			"repo":    map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
		}
		go h.Events.Emit(context.Background(), repo.ID, "push", payload)
		h.Store.RecordActivity(ctx, repo.ID, actorID, "push", payload)
	}
}

func (h *Server) reindex(repo *store.Repo, branch, sha string) {
	ctx := context.Background()
	if err := h.Store.PurgeIndex(ctx, repo.ID, branch); err != nil {
		slog.Warn("search: purge failed", "repo", repo.OwnerUsername+"/"+repo.Name, "err", err)
		return
	}
	files, err := h.Git.CollectIndexable(repo.OwnerUsername, repo.Name, sha)
	if err != nil {
		slog.Warn("search: collect failed", "repo", repo.OwnerUsername+"/"+repo.Name, "err", err)
		return
	}
	for _, f := range files {
		_ = h.Store.IndexFile(ctx, repo.ID, branch, f.Path, f.Content)
	}
	slog.Info("search: indexed", "repo", repo.OwnerUsername+"/"+repo.Name, "files", len(files))
}
