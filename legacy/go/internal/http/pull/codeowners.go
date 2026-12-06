package pull

import (
	"context"
	"errors"
	"fmt"
	"strconv"
	"strings"
	"time"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
)

const maxCodeownersBytes = 256 << 10

var codeownerFilePaths = []string{".forge/CODEOWNERS", ".github/CODEOWNERS", "CODEOWNERS"}

func (h *Handler) loadCodeowners(repo *store.Repo, revision string) ([]gitsvc.CodeownersRule, error) {
	for _, name := range codeownerFilePaths {
		data, err := h.Git.ReadRevisionFile(repo.OwnerUsername, repo.Name, revision, name, maxCodeownersBytes)
		if errors.Is(err, gitsvc.ErrNotFound) {
			continue
		}
		if err != nil {
			return nil, err
		}
		rules := gitsvc.ParseCodeowners(string(data))
		if len(rules) > 4096 {
			return nil, errors.New("too many CODEOWNERS rules")
		}
		if err := gitsvc.CheckCodeowners(rules); err != nil {
			return nil, err
		}
		return rules, nil
	}
	return nil, gitsvc.ErrNotFound
}

func (h *Handler) codeownerIDs(ctx context.Context, repo *store.Repo, owner string) ([]int64, error) {
	if root, _, group := strings.Cut(owner, "/"); group {
		if repo.OrgID == nil {
			return nil, nil
		}
		namespace, err := h.Store.GetOrgByID(ctx, *repo.OrgID)
		if err != nil {
			return nil, err
		}
		repoRoot, _, _ := strings.Cut(namespace.Path, "/")
		if root != repoRoot {
			return nil, nil
		}
		org, err := h.Store.ResolveOrgByPath(ctx, owner)
		if err != nil || org == nil {
			return nil, err
		}
		members, err := h.Store.ListOrgMembers(ctx, org.ID)
		if err != nil {
			return nil, err
		}
		ids := make([]int64, 0, len(members))
		for _, member := range members {
			ids = append(ids, member.UserID)
		}
		return ids, nil
	}
	user, err := h.Store.GetUserByUsername(ctx, owner)
	if errors.Is(err, store.ErrNotFound) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	return []int64{user.ID}, nil
}

func (h *Handler) codeownerGate(ctx context.Context, repo *store.Repo, pr *store.PullRequest,
	base, head, proposed string) (string, bool) {
	if proposed == "" {
		tree, err := h.Git.PreviewMergeTree(ctx, repo.OwnerUsername, repo.Name, base, head)
		if errors.Is(err, gitsvc.ErrMergeConflict) {
			return "source changes conflict with the target branch", false
		}
		if err != nil {
			return "could not preview the merge result", false
		}
		proposed = tree
	}
	targetRules, err := h.loadCodeowners(repo, base)
	adminReview := errors.Is(err, gitsvc.ErrNotFound)
	if err != nil && !adminReview {
		return "could not evaluate CODEOWNERS on the target branch", false
	}
	paths, err := h.Git.ChangedRevisionPaths(ctx, repo.OwnerUsername, repo.Name, base, proposed, false)
	if err != nil {
		return "could not evaluate paths changed by the merge", false
	}
	var policyPaths []string
	for _, path := range paths {
		for _, policy := range codeownerFilePaths {
			if path == policy || strings.HasPrefix(path, policy+"/") {
				policyPaths = append(policyPaths, path)
				break
			}
		}
	}
	if adminReview || len(policyPaths) != 0 {
		if _, err := h.loadCodeowners(repo, proposed); err != nil {
			return "the merge result must contain a valid CODEOWNERS file", false
		}
		for _, path := range policyPaths {
			owners, err := gitsvc.MatchedCodeownerRules(ctx, targetRules, []string{path})
			if err != nil {
				return "could not evaluate CODEOWNERS on the target branch", false
			}
			adminReview = adminReview || len(owners) == 0
		}
	}
	rules, err := gitsvc.MatchedCodeownerRules(ctx, targetRules, paths)
	if err != nil {
		return "could not evaluate CODEOWNERS on the target branch", false
	}
	if len(rules) == 0 && !adminReview {
		return "", true
	}
	reviews, err := h.Store.ReviewApproversAtHead(ctx, pr.ID, head)
	if err != nil {
		return "could not verify code owner approvals", false
	}
	approved := make(map[int64]bool, len(reviews))
	adminApproved := false
	for _, review := range reviews {
		if review.UserID != pr.AuthorID && h.Store.CanWrite(ctx, repo, review.UserID, review.IsAdmin) {
			approved[review.UserID] = true
			adminApproved = adminApproved || (adminReview && h.Store.CanAdminRepoCtx(ctx, repo, review.UserID, review.IsAdmin))
		}
	}
	if adminReview && !adminApproved {
		return "a repository administrator must approve changes to an unowned CODEOWNERS file", false
	}
	principals := make(map[string]bool)
	for _, rule := range rules {
		satisfied := false
		for _, owner := range rule.Owners {
			if _, known := principals[owner]; !known {
				ids, err := h.codeownerIDs(ctx, repo, owner)
				if err != nil {
					return "could not verify code owner membership", false
				}
				for _, id := range ids {
					if approved[id] {
						principals[owner] = true
						break
					}
				}
				if _, found := principals[owner]; !found {
					principals[owner] = false
				}
			}
			if principals[owner] {
				satisfied = true
				break
			}
		}
		if !satisfied {
			return fmt.Sprintf("code owner approval required for %q", rule.Pattern), false
		}
	}
	return "", true
}

func (h *Handler) assignCodeowners(repo *store.Repo, pr *store.PullRequest) {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	base, err := h.Git.BranchCommit(repo.OwnerUsername, repo.Name, pr.TargetBranch)
	if err != nil {
		return
	}
	targetRules, err := h.loadCodeowners(repo, base)
	if err != nil || len(targetRules) == 0 {
		return
	}
	paths, err := h.Git.ChangedRevisionPaths(ctx, repo.OwnerUsername, repo.Name, base, h.reviewHead(repo, pr), true)
	if err != nil {
		return
	}
	rules, err := gitsvc.MatchedCodeownerRules(ctx, targetRules, paths)
	if err != nil {
		return
	}
	seen := map[int64]bool{pr.AuthorID: true}
	resolved := map[string]bool{}
	for _, rule := range rules {
		for _, owner := range rule.Owners {
			if resolved[owner] {
				continue
			}
			resolved[owner] = true
			ids, err := h.codeownerIDs(ctx, repo, owner)
			if err != nil {
				continue
			}
			for _, id := range ids {
				if seen[id] {
					continue
				}
				seen[id] = true
				user, err := h.Store.GetActiveUserByID(ctx, id)
				if err != nil || !h.Store.CanWrite(ctx, repo, id, user.IsAdmin) {
					continue
				}
				if err := h.Store.MarkReviewerAsCodeowner(ctx, pr.ID, id); err != nil {
					continue
				}
				link := "/" + repo.OwnerUsername + "/" + repo.Name + "/prs/" + strconv.Itoa(pr.Number)
				h.Store.Notify(ctx, id, &repo.ID, "review_requested", "CODEOWNERS: review requested on "+pr.Title, link)
			}
		}
	}
}
