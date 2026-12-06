package ci

import (
	"context"
	"encoding/hex"
	"errors"
	"strings"

	"github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
)

// JobSecrets enforces the same secret policy for both local and external jobs.
func (e *Engine) JobSecrets(ctx context.Context, repo *store.Repo, pipeline *store.Pipeline) (map[string]string, error) {
	if len(e.secretKey) == 0 || repo.ID != pipeline.RepoID {
		return nil, nil
	}
	switch pipeline.Trigger {
	case "push", "manual", "schedule":
	default:
		return nil, nil
	}
	if e.protectSecrets {
		allowed, err := e.commitOnProtectedBranch(ctx, repo, pipeline)
		if err != nil || !allowed {
			return nil, err
		}
	}
	return e.st.SecretValues(ctx, repo.ID, e.secretKey)
}

func (e *Engine) commitOnProtectedBranch(ctx context.Context, repo *store.Repo, pipeline *store.Pipeline) (bool, error) {
	// Older runs store a short branch name. Pushes to tags retain refs/tags/.
	branch := strings.TrimPrefix(pipeline.Ref, "refs/heads/")
	if branch == "" || (branch == pipeline.Ref && strings.HasPrefix(branch, "refs/")) {
		return false, nil
	}
	if _, err := hex.DecodeString(pipeline.CommitSHA); err != nil || len(pipeline.CommitSHA) != 40 {
		return false, nil
	}
	// Pin the branch head before reading the protection. A concurrent policy
	// removal and push cannot substitute a new head into this authorization.
	head, err := e.git.BranchCommit(repo.OwnerUsername, repo.Name, branch)
	if errors.Is(err, git.ErrNotFound) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	rule, err := e.st.MatchProtection(ctx, repo.ID, branch)
	if err != nil || rule == nil || !rule.RequirePR || !rule.BlockForcePush || !rule.BlockDeletion || rule.RequiredApprovals < 1 {
		return false, err
	}
	return strings.EqualFold(head, pipeline.CommitSHA), nil
}
