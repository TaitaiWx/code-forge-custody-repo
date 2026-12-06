package git

import (
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"strings"

	"golang.org/x/sys/unix"
)

// VerifyWikiRepository accepts an unmarked legacy wiki while rejecting an
// ordinary repository or a wiki marked as belonging to a different repo ID.
func VerifyWikiRepository(path string, id int64) error {
	if _, err := os.Lstat(filepath.Join(path, ".forged-repo-id")); !errors.Is(err, os.ErrNotExist) {
		if err != nil {
			return err
		}
		return errors.New("wiki path belongs to an ordinary repository")
	}
	marker, err := os.OpenFile(filepath.Join(path, ".forged-wiki-id"), os.O_RDONLY|unix.O_NOFOLLOW|unix.O_NONBLOCK, 0)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	defer marker.Close()
	info, err := marker.Stat()
	if err != nil {
		return err
	}
	if !info.Mode().IsRegular() {
		return errors.New("invalid wiki identity file")
	}
	value, err := io.ReadAll(io.LimitReader(marker, 32))
	if err != nil {
		return err
	}
	if len(value) == 32 || strings.TrimSpace(string(value)) != strconv.FormatInt(id, 10) {
		return errors.New("wiki belongs to another repository")
	}
	return nil
}

// ValidateWikiPath rejects unsafe intermediate directories before go-git
// opens a sidecar. A missing sidecar can be initialized by a writer.
func (s *Service) ValidateWikiPath(owner, name string, id int64) error {
	path := s.root
	segments := append(strings.Split(owner, "/"), name)
	for _, component := range segments {
		if component == "" || component == "." || component == ".." || strings.ContainsAny(component, "/\\\x00") {
			return errors.New("invalid wiki path")
		}
	}
	for _, component := range segments[:len(segments)-1] {
		path = filepath.Join(path, component)
		entry, err := os.Lstat(path)
		if err != nil {
			return err
		}
		if !entry.IsDir() {
			return errors.New("invalid wiki directory")
		}
	}
	main := filepath.Join(path, name+".git")
	entry, err := os.Lstat(main)
	if err != nil {
		return err
	}
	if !entry.IsDir() {
		return errors.New("invalid main repository directory")
	}
	if err := verifyRepositoryIdentity(main, id); err != nil {
		return err
	}
	wiki := filepath.Join(path, name+".wiki.git")
	entry, err = os.Lstat(wiki)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	if !entry.IsDir() {
		return errors.New("invalid wiki directory")
	}
	return VerifyWikiRepository(wiki, id)
}

// RepositoryTransferPending detects the journal used by the Rust transfer
// service so Go cannot initialize a wiki during interrupted recovery.
func (s *Service) RepositoryTransferPending(id int64) (bool, error) {
	directory := filepath.Join(s.root, ".forged-transfers")
	info, err := os.Lstat(directory)
	if errors.Is(err, os.ErrNotExist) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	if !info.IsDir() {
		return false, errors.New("invalid repository transfers directory")
	}
	_, err = os.Lstat(filepath.Join(directory, fmt.Sprintf("%d.json", id)))
	if errors.Is(err, os.ErrNotExist) {
		return false, nil
	}
	return err == nil, err
}
