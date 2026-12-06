package httpx

import (
	"context"
	"errors"
	"net/http"
	"os"
	"path/filepath"
	"strings"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
)

var ErrGitStorageCheckUnavailable = errors.New("could not check repository storage")
var ErrMergeQueueRequired = errors.New("target branch requires the merge queue")
var ErrOrgApprovalRequired = errors.New("branch requires a pull request under the organization approval policy")
var ErrOrgDefaultBranchManaged = errors.New("the default branch is governed by an organization approval rule")

func (h *Server) LockRepositoryApprovals(ctx context.Context, repoID int64) (*os.File, error) {
	root, err := h.Store.RepoApprovalRoot(ctx, repoID)
	if err != nil || root == 0 {
		return nil, err
	}
	return h.Git.LockGroupApprovals(ctx, root, false)
}

func (h *Server) OrganizationApprovalMinimum(ctx context.Context, repo *store.Repo, branch string) (int, error) {
	if repo.OrgID == nil {
		return 0, nil
	}
	defaultBranch, err := h.Git.AdvertisedDefaultBranch(repo.OwnerUsername, repo.Name)
	if err != nil {
		return 0, err
	}
	return h.Store.RepoApprovalMinimum(ctx, repo.ID, branch, defaultBranch == branch)
}

// CheckOrgBranchWrite requires existing governed branches to advance through
// an approved PR. Administrators can seed a new branch for future reviews.
func (h *Server) CheckOrgBranchWrite(ctx context.Context, repo *store.Repo, branch, pusher string, creating bool) error {
	minimum, err := h.OrganizationApprovalMinimum(ctx, repo, branch)
	if err != nil || minimum == 0 {
		return err
	}
	if creating && pusher != "" {
		u, err := h.Store.GetUserByUsername(ctx, pusher)
		if err != nil && !errors.Is(err, store.ErrNotFound) {
			return err
		}
		if u != nil && !u.Deleted && h.Store.CanAdminRepoCtx(ctx, repo, u.ID, u.IsAdmin) {
			return nil
		}
	}
	return ErrOrgApprovalRequired
}

func (h *Server) CheckMergeQueueRequired(ctx context.Context, repoID int64, branch string) error {
	workflow, err := h.Store.MergeQueueWorkflow(ctx, repoID, branch)
	if err == nil && workflow != "" {
		return ErrMergeQueueRequired
	}
	return err
}

func (h *Server) AllowDirectBranchUpdate(w http.ResponseWriter, r *http.Request, repoID int64, branch string) bool {
	if err := h.CheckMergeQueueRequired(r.Context(), repoID, branch); err != nil {
		if errors.Is(err, ErrMergeQueueRequired) {
			WriteError(w, http.StatusConflict, err.Error())
		} else {
			WriteError(w, http.StatusServiceUnavailable, "could not check merge queue settings")
		}
		return false
	}
	return true
}

// AllowBranchWrite applies to direct file changes. Pull request merges use
// AllowDirectBranchUpdate and their separate review gate.
func (h *Server) AllowBranchWrite(w http.ResponseWriter, r *http.Request, repo *store.Repo, branch string) bool {
	return h.allowBranchWrite(w, r, repo, branch, false)
}

func (h *Server) AllowBranchCreation(w http.ResponseWriter, r *http.Request, repo *store.Repo, branch string) bool {
	return h.allowBranchWrite(w, r, repo, branch, true)
}

func (h *Server) allowBranchWrite(w http.ResponseWriter, r *http.Request, repo *store.Repo, branch string, creating bool) bool {
	if !h.AllowDirectBranchUpdate(w, r, repo.ID, branch) {
		return false
	}
	var pusher string
	if actor := auth.FromContext(r.Context()); actor != nil {
		pusher = actor.Username
	}
	if err := h.CheckOrgBranchWrite(r.Context(), repo, branch, pusher, creating); err != nil {
		if !WriteBranchApprovalError(w, err) {
			WriteError(w, http.StatusServiceUnavailable, "could not check organization approval policy")
		}
		return false
	}
	protection, err := h.Store.MatchProtection(r.Context(), repo.ID, branch)
	if err != nil {
		WriteError(w, http.StatusServiceUnavailable, "could not check branch protection")
		return false
	}
	if protection != nil && (protection.RequirePR || protection.RequireCodeownerReview) {
		WriteError(w, http.StatusForbidden, "branch requires a pull request")
		return false
	}
	return true
}

func WriteBranchApprovalError(w http.ResponseWriter, err error) bool {
	if errors.Is(err, ErrOrgApprovalRequired) {
		WriteError(w, http.StatusForbidden, err.Error())
		return true
	}
	if errors.Is(err, ErrOrgDefaultBranchManaged) {
		WriteError(w, http.StatusConflict, err.Error())
		return true
	}
	return false
}

// WriteStorageError handles an upload that definitively could not be admitted.
func WriteStorageError(w http.ResponseWriter, err error) bool {
	switch {
	case errors.Is(err, store.ErrStorageQuotaExceeded):
		WriteError(w, http.StatusInsufficientStorage, err.Error())
	case errors.Is(err, store.ErrStorageReservationExpired):
		WriteError(w, http.StatusConflict, err.Error())
	case errors.Is(err, ErrGitStorageCheckUnavailable):
		WriteError(w, http.StatusServiceUnavailable, err.Error())
	default:
		return false
	}
	return true
}

// CheckRepoGitStorage measures the bare directory after new objects have been
// staged. Git's receive quarantine lives inside the repository directory.
func (h *Server) CheckRepoGitStorage(ctx context.Context, repoID int64, path string) error {
	limited, err := h.Store.GitStorageLimited(ctx, repoID)
	if err != nil || !limited {
		return err
	}
	size, err := gitsvc.RepositoryStorageBytes(path)
	if err != nil {
		return err
	}
	return h.Store.CheckGitStorage(ctx, repoID, size)
}

func (h *Server) RepoPublisher(ctx context.Context, repoID int64, pusher string, merge *gitsvc.RecordedMerge,
	gates ...func(gitsvc.RefUpdate) error) (gitsvc.RefPublisher, string) {
	publish, id := h.PushJournal.Publisher(ctx, repoID, pusher, merge)
	if publish == nil {
		publish = gitsvc.DirectRefPublisher(ctx)
	}
	return func(path string, update gitsvc.RefUpdate) error {
		branch, isBranch := strings.CutPrefix(update.Name, "refs/heads/")
		if isBranch && (merge == nil || merge.QueueEntry == 0) {
			if err := h.CheckMergeQueueRequired(ctx, repoID, branch); err != nil {
				return err
			}
		}
		if isBranch && merge == nil {
			lock, err := h.Git.LockMergeQueue(ctx, repoID)
			if err != nil {
				return err
			}
			defer lock.Close()
		}
		var branchRepo *store.Repo
		if isBranch {
			repo, err := h.Store.GetActiveRepoByID(ctx, repoID)
			if err != nil {
				return err
			}
			actual, err := filepath.Abs(path)
			if err != nil {
				return err
			}
			canonical, err := filepath.Abs(h.Git.Path(repo.OwnerUsername, repo.Name))
			if err != nil {
				return err
			}
			if repo.IsArchived || actual != canonical {
				return gitsvc.ErrRefChanged
			}
			if update.UpdateHead {
				empty, err := h.Git.IsEmpty(repo.OwnerUsername, repo.Name)
				if err != nil {
					return err
				}
				if !empty {
					return gitsvc.ErrInitialBranchExists
				}
			}
			branchRepo = repo
		}
		deleting := strings.Trim(update.After, "0") == ""
		if !deleting {
			if err := h.CheckRepoGitStorage(ctx, repoID, path); err != nil {
				if errors.Is(err, store.ErrStorageQuotaExceeded) {
					return err
				}
				return ErrGitStorageCheckUnavailable
			}
			if _, err := h.ScanSecretPush(ctx, repoID, path, pusher, "web", "", []string{update.After}); err != nil {
				return err
			}
		}
		if isBranch {
			lock, err := h.LockRepositoryApprovals(ctx, repoID)
			if err != nil {
				return err
			}
			if lock != nil {
				defer lock.Close()
				if update.UpdateHead && branch != branchRepo.DefaultBranch {
					managed, err := h.Store.RepoHasGroupApprovalRules(ctx, repoID, true)
					if err != nil {
						return err
					}
					if managed {
						return ErrOrgDefaultBranchManaged
					}
				}
			}
		}
		if isBranch && merge == nil {
			creating := !deleting && strings.Trim(update.Before, "0") == ""
			if err := h.CheckOrgBranchWrite(ctx, branchRepo, branch, pusher, creating); err != nil {
				return err
			}
			if err := h.CheckMergeQueueRequired(ctx, repoID, branch); err != nil {
				return err
			}
			protection, err := h.Store.MatchProtection(ctx, repoID, branch)
			if err != nil {
				return err
			}
			if protection != nil && (protection.RequirePR || protection.RequireCodeownerReview) {
				return errors.New("branch requires a pull request")
			}
		}
		for _, gate := range gates {
			if err := gate(update); err != nil {
				return err
			}
		}
		return publish(path, update)
	}, id
}
