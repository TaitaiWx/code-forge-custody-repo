package mirror

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"sync"
	"time"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
)

const mirrorInterval = 10 * time.Minute
const mirrorTimeout = 5 * time.Minute

type Service struct {
	Policy Policy
	store  *store.Store
	git    *gitsvc.Service
	key    []byte
}

func New(st *store.Store, git *gitsvc.Service, key []byte, policy Policy) *Service {
	return &Service{Policy: policy, store: st, git: git, key: key}
}

func (s *Service) Start(ctx context.Context) func() {
	if s == nil || !s.Policy.Available() {
		return func() {}
	}
	ctx, cancel := context.WithCancel(ctx)
	var workers sync.WaitGroup
	for range 2 {
		workers.Go(func() {
			for ctx.Err() == nil {
				worked, err := s.ProcessOne(ctx)
				if err != nil && ctx.Err() == nil {
					slog.Warn("could not process push mirror queue", "err", err)
				}
				if worked && err == nil {
					continue
				}
				select {
				case <-ctx.Done():
				case <-time.After(2 * time.Second):
				}
			}
		})
	}
	return func() { cancel(); workers.Wait() }
}

func (s *Service) ProcessOne(ctx context.Context) (bool, error) {
	if s == nil || !s.Policy.Available() {
		return false, nil
	}
	list, err := s.store.DuePushMirrors(ctx, time.Now(), 32)
	if err != nil {
		return false, err
	}
	for _, candidate := range list {
		worked, err := s.process(ctx, candidate)
		if worked || err != nil {
			return worked, err
		}
	}
	return false, nil
}

func (s *Service) process(ctx context.Context, candidate store.PushMirrorWork) (bool, error) {
	locationCtx, cancelLocation := context.WithTimeout(ctx, time.Second)
	location, err := s.git.LockRepositoryLocation(locationCtx, candidate.RepoID, false)
	cancelLocation()
	if errors.Is(err, context.DeadlineExceeded) && ctx.Err() == nil {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	defer location.Close()
	lock, err := s.git.TryLockPushMirror(candidate.ID)
	if err != nil || lock == nil {
		return false, err
	}
	defer lock.Close()
	config, err := s.store.GetPushMirror(ctx, candidate.RepoID, candidate.ID)
	if errors.Is(err, store.ErrNotFound) || err == nil && (!config.Enabled || config.DueAtMS > time.Now().UnixMilli()) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	repo, err := s.store.GetActiveRepoByID(ctx, candidate.RepoID)
	if errors.Is(err, store.ErrNotFound) || err == nil && repo.IsArchived {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	if repo.OrgID == nil {
		ownerCtx, cancelOwner := context.WithTimeout(ctx, time.Second)
		ownerLock, err := s.git.LockPersonalMirrors(ownerCtx, repo.OwnerID, false)
		cancelOwner()
		if errors.Is(err, context.DeadlineExceeded) && ctx.Err() == nil {
			return false, nil
		}
		if err != nil {
			return false, err
		}
		defer ownerLock.Close()
		// Account deactivation may have committed while the location was locked.
		if _, err := s.store.GetActiveRepoByID(ctx, repo.ID); err != nil {
			if errors.Is(err, store.ErrNotFound) {
				return false, nil
			}
			return false, err
		}
	}
	if err := s.store.StartPushMirror(ctx, config.ID); err != nil {
		return false, err
	}
	job, cancel := context.WithTimeout(ctx, mirrorTimeout)
	conflicts, syncErr := s.sync(job, repo, config)
	cancel()
	if ctx.Err() != nil {
		// The due time is left in place for the next worker to resume.
		return true, ctx.Err()
	}
	status, reason, next := "success", "", time.Now().Add(mirrorInterval)
	if syncErr != nil || conflicts != 0 {
		delay := 30 * time.Second << min(config.Failures, 5)
		next = time.Now().Add(min(delay, mirrorInterval))
		status = "failed"
		switch {
		case errors.Is(syncErr, context.DeadlineExceeded):
			reason = "the destination did not finish within five minutes"
		case syncErr != nil:
			reason = syncErr.Error()
		default:
			status, reason = "diverged", fmt.Sprintf("%d destination refs have independent changes", conflicts)
		}
	}
	return true, s.store.FinishPushMirror(ctx, config, status, reason, next)
}

func (s *Service) sync(ctx context.Context, repo *store.Repo, config *store.PushMirror) (int, error) {
	url, err := s.Policy.Destination(config.URL)
	if err != nil {
		return 0, err
	}
	var credential string
	if config.Credential != "" {
		credential, err = store.DecryptSecret(s.key, config.Credential)
		if err != nil {
			return 0, errors.New("the mirror credential could not be decrypted")
		}
	}
	local, err := s.git.Snapshot(repo.OwnerUsername, repo.Name)
	if err != nil {
		return 0, errors.New("could not read the source branch and tag refs")
	}
	git, cleanup, err := newTransport(url, s.git.Path(repo.OwnerUsername, repo.Name), config.Username, credential)
	if err != nil {
		return 0, err
	}
	defer cleanup()
	return git.sync(ctx, local, config.SyncedRefs, config.PruneDeleted, config.OverwriteDiverged, func(refs map[string]string) error {
		if err := s.store.SavePushMirrorRefs(ctx, config.ID, refs); err != nil {
			return errors.New("could not record the destination refs after synchronization")
		}
		return nil
	})
}
