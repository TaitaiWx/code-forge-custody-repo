package pull

import (
	"context"
	"encoding/json"
	"errors"
	"log/slog"
	"net/http"
	"strings"
	"time"

	"github.com/go-git/go-git/v5/plumbing"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

var errForkSourceGone = errors.New("fork source repository or branch is no longer available")
var errForkSnapshotStale = errors.New("fork branch changed; refresh the pull request and review its current commit")

// =============================================================================
// Cross-fork PR: list compatible source repos (forks of this repo) for the
// "compare across forks" UI.
// =============================================================================

func (h *Handler) ListForkSources(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	// Source candidates: this repo + all forks of it (or, if this IS a fork,
	// the parent + the parent's forks).
	rootID := repo.ID
	if repo.ParentID != nil {
		rootID = *repo.ParentID
	}
	root, err := h.Store.GetRepoByID(r.Context(), rootID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	forks, _ := h.Store.ListForksOfRepo(r.Context(), rootID)
	out := []map[string]any{}
	viewerID, isAdmin := httpx.UIDFromAuth(r)
	if !h.Store.IsRepoDeleted(r.Context(), root.ID) && h.Store.CanRead(r.Context(), root, viewerID, isAdmin) {
		out = append(out, map[string]any{"id": root.ID, "owner": root.OwnerUsername, "name": root.Name, "is_root": true})
	}
	for _, f := range forks {
		if f.IsPrivate && !h.Store.CanWrite(r.Context(), f, viewerID, isAdmin) {
			continue
		}
		out = append(out, map[string]any{
			"id": f.ID, "owner": f.OwnerUsername, "name": f.Name, "is_root": false,
		})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type crossForkPRReq struct {
	Title        string `json:"title"`
	Description  string `json:"description"`
	SourceOwner  string `json:"source_owner"`
	SourceName   string `json:"source_name"`
	SourceBranch string `json:"source_branch"`
	TargetBranch string `json:"target_branch"`
}

// POST /api/repos/{owner}/{name}/cross-fork-prs — create a PR whose head ref
// lives in a different repo (the source must be a fork that shares lineage
// with the target).
func (h *Handler) CreateCrossForkPR(w http.ResponseWriter, r *http.Request) {
	target, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	var req crossForkPRReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.SourceOwner == "" || req.SourceName == "" || req.SourceBranch == "" {
		httpx.WriteError(w, http.StatusBadRequest, "source_owner + source_name + source_branch required")
		return
	}
	if strings.TrimSpace(req.Title) == "" || target.IsArchived {
		httpx.WriteError(w, http.StatusBadRequest, "an active target repository and a title are required")
		return
	}
	if req.TargetBranch == "" {
		req.TargetBranch = target.DefaultBranch
	}
	source, err := h.Store.GetRepo(r.Context(), req.SourceOwner, req.SourceName)
	if err != nil || h.Store.IsRepoDeleted(r.Context(), source.ID) {
		httpx.WriteError(w, http.StatusNotFound, "source repo not found")
		return
	}
	// Private source repositories require write access for cross-fork PRs.
	if source.IsPrivate && !h.Store.CanWrite(r.Context(), source, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "no write access to private source repo")
		return
	}
	// Lineage check: source and target must share a root.
	if source.ID == target.ID || !sharesLineage(r.Context(), h.Store, source, target) {
		httpx.WriteError(w, http.StatusBadRequest, "source repo is not a fork of target (or its parent)")
		return
	}
	if err := plumbing.NewBranchReferenceName(req.SourceBranch).Validate(); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid source branch")
		return
	}
	lock := h.lockReviewWrite(w, r, target.ID)
	if lock == nil {
		return
	}
	defer lock.Close()
	if _, err := h.Git.BranchCommit(target.OwnerUsername, target.Name, req.TargetBranch); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "target branch not found")
		return
	}
	destRef := gitsvc.NewForkSnapshotRef(source.ID, req.SourceBranch)
	head, err := h.importForkSnapshot(r.Context(), target, source, u.Username, req.SourceBranch, destRef)
	if err != nil {
		if errors.Is(err, errForkSourceGone) {
			httpx.WriteError(w, http.StatusBadRequest, "source branch not found")
			return
		}
		writeForkImportError(w, err)
		return
	}
	// Validate the resulting ref exists + we have a real diff.
	if _, err := h.Git.Compare(target.OwnerUsername, target.Name, req.TargetBranch, destRef); err != nil {
		h.discardForkSnapshot(target, destRef, head)
		httpx.WriteError(w, http.StatusBadRequest, "compare across forks: "+err.Error())
		return
	}
	pr, err := h.Store.CreateForkPR(r.Context(), target.ID, u.ID, req.Title, req.Description, destRef, req.TargetBranch, source.ID)
	if err != nil {
		if pr == nil {
			h.discardForkSnapshot(target, destRef, head)
		}
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	h.Audit(r, "pr.cross_fork_open", "repo", target.ID,
		target.OwnerUsername+"/"+target.Name,
		map[string]any{
			"source": source.OwnerUsername + "/" + source.Name + ":" + req.SourceBranch,
			"target": req.TargetBranch, "pr_number": pr.Number,
		})
	go h.assignCodeowners(target, pr)
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{
		"id": pr.ID, "number": pr.Number, "head_ref": destRef,
		"source_repo": map[string]any{"id": source.ID, "owner": source.OwnerUsername, "name": source.Name},
	})
}

// forkSource validates the persisted association between the PR's imported ref
// and its actual fork. The import lives in the target's Git object database.
func (h *Handler) forkSource(ctx context.Context, target *store.Repo, pr *store.PullRequest) (*store.Repo, string, error) {
	branch, _ := gitsvc.ForkSnapshotBranch(pr.SourceBranch, pr.SourceRepoID)
	if pr.SourceRepoID == 0 || pr.SourceRepoID == target.ID || branch == "" {
		return nil, "", errForkSourceGone
	}
	source, err := h.Store.GetActiveRepoByID(ctx, pr.SourceRepoID)
	if errors.Is(err, store.ErrNotFound) {
		return nil, "", errForkSourceGone
	}
	return source, branch, err
}

func (h *Handler) discardForkSnapshot(repo *store.Repo, ref, head string) {
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	if err := h.Git.DropForkSnapshot(ctx, repo.OwnerUsername, repo.Name, ref, head); err != nil {
		slog.Warn("discard unused fork snapshot", "repo_id", repo.ID, "err", err)
	}
}

func (h *Handler) importForkSnapshot(ctx context.Context, target, source *store.Repo, actor, branch, destRef string) (string, error) {
	ctx, cancel := context.WithTimeout(ctx, 30*time.Second)
	defer cancel()
	head, err := h.Git.BranchCommit(source.OwnerUsername, source.Name, branch)
	if errors.Is(err, gitsvc.ErrNotFound) {
		return "", errForkSourceGone
	}
	if err != nil {
		return "", err
	}
	targetPath := h.Git.Path(target.OwnerUsername, target.Name)
	if err := h.CheckRepoGitStorage(ctx, target.ID, targetPath); err != nil {
		return "", err
	}
	if err := h.CheckForkSecretContent(ctx, target.ID, actor, targetPath, h.Git.Path(source.OwnerUsername, source.Name), head); err != nil {
		return "", err
	}
	if err := h.Git.FetchFromRepo(ctx, target.OwnerUsername, target.Name, source.OwnerUsername, source.Name, head, destRef); err != nil {
		return "", err
	}
	return head, nil
}

func writeForkImportError(w http.ResponseWriter, err error) {
	if httpx.WriteSecretProtectionError(w, err) || httpx.WriteStorageError(w, err) {
		return
	}
	if errors.Is(err, errForkSourceGone) {
		httpx.WriteError(w, http.StatusConflict, err.Error())
		return
	}
	httpx.WriteError(w, http.StatusServiceUnavailable, "could not update the fork snapshot")
}

func (h *Handler) RefreshFork(w http.ResponseWriter, r *http.Request) {
	pr, target, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	if pr.SourceRepoID == 0 {
		httpx.WriteError(w, http.StatusNotFound, "pull request has no fork source")
		return
	}
	lock := h.lockReviewWrite(w, r, target.ID)
	if lock == nil {
		return
	}
	defer lock.Close()
	ctx := r.Context()
	pr, err := h.Store.GetPRByID(ctx, pr.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not reload the pull request")
		return
	}
	if pr.State != "open" || target.IsArchived {
		httpx.WriteError(w, http.StatusConflict, "only open pull requests on active repositories can be refreshed")
		return
	}
	source, branch, err := h.forkSource(ctx, target, pr)
	if err != nil {
		writeForkImportError(w, err)
		return
	}
	u := auth.FromContext(ctx)
	if !h.Store.CanWrite(ctx, source, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access to the source fork is required")
		return
	}
	previous := h.reviewHead(target, pr)
	destRef := pr.SourceBranch
	if _, shared := gitsvc.ForkSnapshotBranch(pr.SourceBranch, source.ID); shared {
		destRef = gitsvc.NewForkSnapshotRef(source.ID, branch)
	}
	head, err := h.importForkSnapshot(ctx, target, source, u.Username, branch, destRef)
	if err != nil {
		writeForkImportError(w, err)
		return
	}
	if destRef != pr.SourceBranch {
		if err := h.Store.ReplaceForkSnapshot(ctx, pr.ID, pr.SourceBranch, destRef); err != nil {
			if errors.Is(err, store.ErrNotFound) {
				h.discardForkSnapshot(target, destRef, head)
			}
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not update the pull request snapshot")
			return
		}
		pr.SourceBranch = destRef
	}
	if head != previous {
		h.Audit(r, "pr.fork_refreshed", "repo", target.ID, target.OwnerUsername+"/"+target.Name,
			map[string]any{"pr_number": pr.Number, "head_sha": head})
		go h.assignCodeowners(target, pr)
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]string{"head_sha": head})
}

// sharesLineage returns true if a and b are forks of the same root, or one is
// the root of the other. Walks parent_id chains shallowly (max 3 hops).
func sharesLineage(ctx context.Context, st *store.Store, a, b *store.Repo) bool {
	rootOf := func(r *store.Repo) int64 {
		cur := r
		for i := 0; i < 3; i++ {
			if cur.ParentID == nil {
				return cur.ID
			}
			next, err := st.GetRepoByID(ctx, *cur.ParentID)
			if err != nil {
				return cur.ID
			}
			cur = next
		}
		return cur.ID
	}
	return rootOf(a) == rootOf(b)
}
