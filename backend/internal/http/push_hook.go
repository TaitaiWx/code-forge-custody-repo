package http

import (
	"context"
	"log/slog"
	"strings"

	"github.com/fengwenxuan/forged/internal/store"
)

// runPushHook diffs before/after ref snapshots, emits push webhook events,
// triggers CI, indexes default-branch contents for code search, and records
// activity for the feed.
func (h *Handler) runPushHook(ctx context.Context, repo *store.Repo, before, after map[string]string, pusherUsername string) {
	// Resolve actor ID for activity log (if pusher is known).
	actorID := int64(0)
	if pusherUsername != "" {
		if u, err := h.store.GetUserByUsername(ctx, pusherUsername); err == nil {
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
		go h.events.Emit(context.Background(), repo.ID, "push", payload)
		h.store.RecordActivity(ctx, repo.ID, actorID, "push", payload)

		if h.ci != nil && len(newSHA) == 40 && newSHA != "0000000000000000000000000000000000000000" {
			pid, err := h.ci.TriggerPush(context.Background(), repo, ref, newSHA)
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
		if h.storage != nil && newSHA != "0000000000000000000000000000000000000000" {
			h.storage.QueueFsck(repo.ID)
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
		go h.events.Emit(context.Background(), repo.ID, "push", payload)
		h.store.RecordActivity(ctx, repo.ID, actorID, "push", payload)
	}
}

func (h *Handler) reindex(repo *store.Repo, branch, sha string) {
	ctx := context.Background()
	if err := h.store.PurgeIndex(ctx, repo.ID, branch); err != nil {
		slog.Warn("search: purge failed", "repo", repo.OwnerUsername+"/"+repo.Name, "err", err)
		return
	}
	files, err := h.git.CollectIndexable(repo.OwnerUsername, repo.Name, sha)
	if err != nil {
		slog.Warn("search: collect failed", "repo", repo.OwnerUsername+"/"+repo.Name, "err", err)
		return
	}
	for _, f := range files {
		_ = h.store.IndexFile(ctx, repo.ID, branch, f.Path, f.Content)
	}
	slog.Info("search: indexed", "repo", repo.OwnerUsername+"/"+repo.Name, "files", len(files))
}
