package git

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"strings"

	"golang.org/x/sys/unix"
)

// ParkRepository moves a repository into the ID-specific directory used by
// both servers. Callers must hold the location lock and database reservation.
// Only remove the returned path after the database transaction commits.
func (s *Service) ParkRepository(owner, name string, id int64, includeWiki bool) (string, error) {
	if pending, err := s.RepositoryTransferPending(id); err != nil || pending {
		return "", errors.Join(err, errors.New("repository transfer requires recovery"))
	}
	live, parked, err := s.deletionPaths(owner, name, id)
	if errors.Is(err, os.ErrNotExist) {
		return "", nil
	}
	if err != nil {
		return "", err
	}
	parent := filepath.Dir(live)
	wiki := filepath.Join(parent, name+".wiki.git")
	if includeWiki {
		entry, err := os.Lstat(wiki)
		if errors.Is(err, os.ErrNotExist) {
			includeWiki = false
		} else if err != nil {
			return "", err
		} else if !entry.IsDir() {
			return "", errors.New("invalid wiki repository directory")
		} else if err := checkDeletionRepository(wiki); err != nil {
			return "", err
		} else if err := VerifyWikiRepository(wiki, id); err != nil {
			return "", err
		}
	}
	if err := checkLiveRepository(live, id); errors.Is(err, os.ErrNotExist) {
		if includeWiki {
			return "", errors.New("repository Git directory is missing while a wiki remains")
		}
		return "", nil
	} else if err != nil {
		return "", err
	}
	if err := os.Mkdir(parked, 0o700); err != nil {
		return "", err
	}
	manifestPath := filepath.Join(parked, "repository.json")
	cleanup := func() {
		_ = os.Remove(manifestPath)
		_ = os.Remove(parked)
	}
	if err := writeDeletionManifest(manifestPath, owner, name, id, includeWiki); err != nil {
		cleanup()
		return "", err
	}
	if err := errors.Join(syncDeletionPath(parked), syncDeletionPath(parent)); err != nil {
		cleanup()
		return "", err
	}
	if err := os.Rename(live, filepath.Join(parked, "repository")); err != nil {
		cleanup()
		return "", err
	}
	if includeWiki {
		if err := os.Rename(wiki, filepath.Join(parked, "wiki")); err != nil {
			// The caller retains the database row and the journal for recovery.
			return parked, fmt.Errorf("park repository wiki: %w", err)
		}
	}
	return parked, errors.Join(syncDeletionPath(parked), syncDeletionPath(parent))
}

// ValidateRepositoryRestore verifies the live Git path under the location
// lock. The caller may only restore a catalog row after this check succeeds.
func (s *Service) ValidateRepositoryRestore(owner, name string, id int64) error {
	if pending, err := s.RepositoryTransferPending(id); err != nil || pending {
		return errors.Join(err, errors.New("repository transfer requires recovery"))
	}
	live, _, err := s.deletionPaths(owner, name, id)
	if err != nil {
		return err
	}
	return checkLiveRepository(live, id)
}

func (s *Service) deletionPaths(owner, name string, id int64) (string, string, error) {
	parent := s.root
	for _, segment := range append(strings.Split(owner, "/"), name) {
		if segment == "" || segment == "." || segment == ".." || strings.ContainsAny(segment, "/\\\x00") {
			return "", "", errors.New("invalid repository location")
		}
	}
	for _, segment := range strings.Split(owner, "/") {
		parent = filepath.Join(parent, segment)
		entry, err := os.Lstat(parent)
		if err != nil {
			return "", "", err
		}
		if !entry.IsDir() {
			return "", "", errors.New("invalid repository parent directory")
		}
	}
	parked := filepath.Join(parent, fmt.Sprintf(".forged-delete-%d", id))
	if _, err := os.Lstat(parked); !errors.Is(err, os.ErrNotExist) {
		return "", "", fmt.Errorf("previous deletion requires recovery at %s", parked)
	}
	return filepath.Join(parent, name+".git"), parked, nil
}

func checkLiveRepository(live string, id int64) error {
	entry, err := os.Lstat(live)
	if err != nil {
		return err
	}
	if !entry.IsDir() {
		return errors.New("invalid repository directory")
	}
	if err := checkDeletionRepository(live); err != nil {
		return err
	}
	return verifyRepositoryIdentity(live, id)
}

func checkDeletionRepository(path string) error {
	head, headErr := os.Lstat(filepath.Join(path, "HEAD"))
	objects, objectsErr := os.Lstat(filepath.Join(path, "objects"))
	if headErr != nil || !head.Mode().IsRegular() || objectsErr != nil || !objects.IsDir() {
		return errors.New("expected a bare Git repository")
	}
	return nil
}

func verifyRepositoryIdentity(path string, id int64) error {
	file, err := os.OpenFile(filepath.Join(path, ".forged-repo-id"), os.O_RDONLY|unix.O_NOFOLLOW|unix.O_NONBLOCK, 0)
	if errors.Is(err, os.ErrNotExist) {
		return nil // Pre-migration repositories have no marker.
	}
	if err != nil {
		return err
	}
	defer file.Close()
	info, err := file.Stat()
	if err != nil {
		return err
	}
	if !info.Mode().IsRegular() {
		return errors.New("invalid repository ID file")
	}
	value, err := io.ReadAll(io.LimitReader(file, 32))
	if err != nil {
		return err
	}
	if len(value) == 32 || strings.TrimSpace(string(value)) != strconv.FormatInt(id, 10) {
		return errors.New("repository identity does not match its catalog entry")
	}
	return nil
}

func writeDeletionManifest(path, owner, name string, id int64, includeWiki bool) error {
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return err
	}
	defer file.Close()
	manifest := struct {
		ID           int64  `json:"repository_id"`
		Namespace    string `json:"namespace"`
		Name         string `json:"name"`
		IncludesWiki bool   `json:"includes_wiki"`
	}{id, owner, name, includeWiki}
	if err := json.NewEncoder(file).Encode(manifest); err != nil {
		return err
	}
	return file.Sync()
}

func syncDeletionPath(path string) error {
	file, err := os.Open(path)
	if err != nil {
		return err
	}
	defer file.Close()
	return file.Sync()
}
