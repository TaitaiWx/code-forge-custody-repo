package httpx

import (
	"context"
	"errors"
	"log/slog"
	"maps"
	"net/http"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/fengwenxuan/forged/internal/ci"
	"github.com/fengwenxuan/forged/internal/events"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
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

// DispatchReceivedPush persists the effects of a Git journal record. The
// journal retains failures, and already committed effects are idempotent.
func (h *Server) DispatchReceivedPush(ctx context.Context, event gitsvc.ReceivedPush) error {
	repo, err := h.Store.GetRepoByID(ctx, event.RepoID)
	if errors.Is(err, store.ErrNotFound) {
		return nil
	}
	if err != nil {
		return err
	}
	if h.Store.IsRepoDeleted(ctx, repo.ID) {
		return nil
	}
	if event.Prepared {
		if err := h.Git.ConfirmPublishedRef(repo.OwnerUsername, repo.Name, event); err != nil {
			return err
		}
	}
	if event.Merge != nil {
		if err := h.dispatchRecordedMerge(ctx, repo, event); err != nil {
			return err
		}
	}
	var actorID int64
	if event.Pusher != "" {
		u, err := h.Store.GetUserByUsername(ctx, event.Pusher)
		if err == nil {
			actorID = u.ID
		} else if !errors.Is(err, store.ErrNotFound) {
			return err
		}
	}
	for _, ref := range event.Updates {
		if ref.Before == ref.After {
			continue
		}
		if err := h.dispatchRefUpdate(store.WithPushEvent(ctx, event.ID, ref.Name), repo, actorID, event, ref); err != nil {
			return err
		}
	}
	if h.PushMirrors != nil && h.PushMirrors.Policy.Available() {
		for _, ref := range event.Updates {
			if ref.Before != ref.After && (strings.HasPrefix(ref.Name, "refs/heads/") || strings.HasPrefix(ref.Name, "refs/tags/")) {
				if err := h.Store.SchedulePushMirrors(ctx, repo.ID, event.ID, time.Now()); err != nil {
					return err
				}
				break
			}
		}
	}
	if event.Prepared {
		return h.Git.DropPublicationReceipt(ctx, repo.OwnerUsername, repo.Name, event)
	}
	return nil
}

func (h *Server) dispatchRecordedMerge(ctx context.Context, repo *store.Repo, event gitsvc.ReceivedPush) error {
	sha := event.Updates[0].After
	winner, err := h.Store.FinalizeRecordedMerge(ctx, repo.ID, event.Merge.PRID, event.ID, sha, event.At)
	if err != nil || !winner {
		return err
	}
	payload := map[string]any{
		"pr": event.Merge.Payload, "merge_commit": sha,
		"repo": map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
	}
	kind := "pr.merged"
	if event.Merge.Auto {
		kind = "pr.auto_merged"
		payload["armed_by"] = event.Pusher
	}
	if event.Merge.QueueEntry != 0 {
		payload["merge_queue_entry_id"] = event.Merge.QueueEntry
	}
	return events.Enqueue(store.WithPushEvent(ctx, event.ID, kind), h.Store, repo.ID, kind, payload, event.At)
}

func (h *Server) dispatchRefUpdate(ctx context.Context, repo *store.Repo, actorID int64, event gitsvc.ReceivedPush, ref gitsvc.RefUpdate) error {
	before := ref.Before
	if strings.Trim(before, "0") == "" {
		before = ""
	}
	deleted := strings.Trim(ref.After, "0") == ""
	payload := map[string]any{
		"ref": ref.Name, "old_sha": before, "new_sha": ref.After, "pusher": event.Pusher,
		"repo": map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
	}
	if deleted {
		payload["deleted"] = true
	}
	if err := events.Enqueue(ctx, h.Store, repo.ID, "push", payload, event.At); err != nil {
		return err
	}
	if err := h.Store.PersistActivity(ctx, repo.ID, actorID, "push", payload); err != nil {
		return err
	}
	if deleted {
		return nil
	}
	if h.CI != nil && !repo.IsArchived {
		id, err := h.triggerRefPipeline(ctx, repo, ref.Name, before, ref.After)
		if err != nil && !errors.Is(err, ci.ErrInvalidWorkflow) {
			return err
		}
		if id > 0 {
			slog.Info("ci: pipeline queued", "repo_id", repo.ID, "ref", ref.Name, "pipeline", id)
		}
		if branch, ok := strings.CutPrefix(ref.Name, "refs/heads/"); ok {
			if err := h.triggerUpdatedPullRequests(ctx, repo, branch, ref.After); err != nil {
				return err
			}
		}
	}
	if ref.Name == "refs/heads/"+repo.DefaultBranch {
		if err := h.refreshPushIndex(ctx, repo.ID, repo.DefaultBranch, ref.After); err != nil {
			return err
		}
	}
	if h.Storage != nil {
		h.Storage.QueueFsck(repo.ID)
	}
	return nil
}

func (h *Server) triggerRefPipeline(ctx context.Context, repo *store.Repo, ref, before, objectID string) (int64, error) {
	if strings.HasPrefix(ref, "refs/tags/") {
		commit, err := h.Git.ResolveTagCommit(repo.OwnerUsername, repo.Name, objectID)
		if errors.Is(err, gitsvc.ErrNotFound) {
			return 0, nil
		}
		if err != nil {
			return 0, err
		}
		return h.CI.TriggerPush(ctx, repo, ref, commit)
	}
	return h.CI.TriggerPushWithPaths(ctx, repo, ref, objectID, func() ([]string, error) {
		return h.Git.ChangedRevisionPaths(ctx, repo.OwnerUsername, repo.Name, before, objectID, false)
	})
}

// RunPushHook diffs before/after ref snapshots, emits push webhook events,
// triggers CI, indexes default-branch contents for code search, and records
// activity for the feed.
func (h *Server) RunPushHook(ctx context.Context, repo *store.Repo, before, after map[string]string, pusherUsername string) {
	if h.PushMirrors != nil && h.PushMirrors.Policy.Available() && !maps.Equal(before, after) {
		if err := h.Store.SchedulePushMirrors(ctx, repo.ID, "", time.Now()); err != nil {
			slog.Warn("schedule push mirrors", "repo_id", repo.ID, "err", err)
		}
	}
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
			pid, err := h.triggerRefPipeline(context.Background(), repo, ref, oldSHA, newSHA)
			if err != nil {
				slog.Warn("ci: trigger failed", "repo", repo.OwnerUsername+"/"+repo.Name, "err", err)
			} else if pid > 0 {
				slog.Info("ci: pipeline queued", "repo", repo.OwnerUsername+"/"+repo.Name, "ref", ref, "pipeline", pid)
			}
			if branch, ok := strings.CutPrefix(ref, "refs/heads/"); ok {
				if err := h.triggerUpdatedPullRequests(ctx, repo, branch, newSHA); err != nil {
					slog.Warn("ci: queue pull requests after branch update", "repo_id", repo.ID, "source", branch, "err", err)
				}
			}
		}

		// If this push touches the default branch, refresh the search index +
		// the cached license/contributor metadata.
		branch := strings.TrimPrefix(ref, "refs/heads/")
		if branch == repo.DefaultBranch && newSHA != "0000000000000000000000000000000000000000" {
			go func() {
				if err := h.refreshPushIndex(context.Background(), repo.ID, branch, newSHA); err != nil {
					slog.Warn("search: refresh failed", "repo_id", repo.ID, "err", err)
				}
			}()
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

func (h *Server) triggerUpdatedPullRequests(ctx context.Context, repo *store.Repo, source, headSHA string) error {
	targets, err := h.Store.OpenPRTargetsForSource(ctx, repo.ID, source)
	if err != nil {
		return err
	}
	for _, target := range targets {
		prCtx := store.WithPushEventScope(ctx, target)
		if err := h.triggerPullRequestCI(prCtx, repo, source, target, headSHA, "synchronize"); err != nil &&
			!errors.Is(err, ci.ErrInvalidWorkflow) && !errors.Is(err, gitsvc.ErrNotFound) {
			return err
		}
	}
	return nil
}

// TriggerPullRequestCI schedules same-repository branches. The route opening
// a PR supplies an empty pin; a push supplies the exact received commit.
func (h *Server) TriggerPullRequestCI(ctx context.Context, repo *store.Repo, source, target, headSHA, action string) {
	if err := h.triggerPullRequestCI(ctx, repo, source, target, headSHA, action); err != nil {
		slog.Warn("ci: queue pull request", "repo_id", repo.ID, "head", headSHA, "err", err)
	}
}

func (h *Server) triggerPullRequestCI(ctx context.Context, repo *store.Repo, source, target, headSHA, action string) error {
	if h.CI == nil || repo.IsArchived || isNonBranchRef(source) || isNonBranchRef(target) {
		return nil
	}
	source = strings.TrimPrefix(source, "refs/heads/")
	target = strings.TrimPrefix(target, "refs/heads/")
	var err error
	if headSHA == "" {
		headSHA, err = h.Git.BranchCommit(repo.OwnerUsername, repo.Name, source)
		if err != nil {
			return err
		}
	}
	targetSHA, err := h.Git.BranchCommit(repo.OwnerUsername, repo.Name, target)
	if err != nil {
		return err
	}
	diff, err := h.Git.Compare(repo.OwnerUsername, repo.Name, targetSHA, headSHA)
	if err != nil {
		return err
	}
	var paths []string
	for _, file := range diff.Files {
		if file.From != "" {
			paths = append(paths, file.From)
		}
		if file.To != "" && file.To != file.From {
			paths = append(paths, file.To)
		}
	}
	_, err = h.CI.TriggerPullRequest(ctx, repo, ci.PullRequestEvent{
		SourceBranch: source, TargetBranch: target, HeadSHA: headSHA, Action: action, Paths: paths,
	})
	return err
}

func isNonBranchRef(ref string) bool {
	return strings.HasPrefix(ref, "refs/") && !strings.HasPrefix(ref, "refs/heads/")
}

func (h *Server) refreshPushIndex(ctx context.Context, repoID int64, branch, sha string) error {
	location, err := h.Git.LockRepositoryLocation(ctx, repoID, false)
	if err != nil {
		return err
	}
	defer location.Close()
	indexLock, err := h.Git.LockRepositoryIndex(ctx, repoID)
	if err != nil {
		return err
	}
	defer indexLock.Close()
	repo, err := h.Store.GetActiveRepoByID(ctx, repoID)
	if errors.Is(err, store.ErrNotFound) {
		return nil
	}
	if err != nil || repo.DefaultBranch != branch {
		return err
	}
	stillCurrent := func() (bool, error) {
		tip, err := h.Git.BranchCommit(repo.OwnerUsername, repo.Name, branch)
		if errors.Is(err, gitsvc.ErrNotFound) {
			return false, nil
		}
		return tip == sha, err
	}
	if current, err := stillCurrent(); err != nil || !current {
		return err
	}
	files, err := h.Git.CollectIndexable(repo.OwnerUsername, repo.Name, sha)
	if err != nil {
		return err
	}
	agg, err := h.Git.AggregateContributors(repo.OwnerUsername, repo.Name, sha, 50000)
	if err != nil {
		return err
	}
	spdxID, licensePath, _ := h.DetectLicenseAt(repo, sha)
	snapshot := store.RepositoryIndexSnapshot{
		Files:        make([]store.IndexedFile, 0, len(files)),
		Contributors: make([]store.Contributor, 0, len(agg)),
		LicenseSPDX:  spdxID,
		LicensePath:  licensePath,
	}
	for _, file := range files {
		if utf8.ValidString(file.Path) && utf8.ValidString(file.Content) && strings.IndexByte(file.Content, 0) == -1 {
			snapshot.Files = append(snapshot.Files, store.IndexedFile{Path: file.Path, Content: file.Content})
		}
	}
	// Multiple anonymous author names can share the same stored email.
	byEmail := make(map[string]int, len(agg))
	for _, author := range agg {
		email := strings.ToValidUTF8(strings.ReplaceAll(author.Email, "\x00", "�"), "�")
		name := strings.ToValidUTF8(strings.ReplaceAll(author.Name, "\x00", "�"), "�")
		if index, ok := byEmail[email]; ok {
			row := &snapshot.Contributors[index]
			row.Commits += author.Commits
			if author.LastSeen.After(row.LastSeen) {
				row.LastSeen, row.Name = author.LastSeen, name
			}
			continue
		}
		byEmail[email] = len(snapshot.Contributors)
		snapshot.Contributors = append(snapshot.Contributors, store.Contributor{
			Email: email, Name: name, Commits: author.Commits, LastSeen: author.LastSeen,
		})
	}
	if current, err := stillCurrent(); err != nil || !current {
		return err
	}
	return h.Store.ReplaceRepositoryIndex(ctx, repo.ID, branch, snapshot, stillCurrent)
}
