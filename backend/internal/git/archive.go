package git

import (
	"archive/tar"
	"archive/zip"
	"compress/gzip"
	"fmt"
	"io"
	"path/filepath"
	"strings"
	"time"

	gogit "github.com/go-git/go-git/v5"
	"github.com/go-git/go-git/v5/plumbing"
	"github.com/go-git/go-git/v5/plumbing/filemode"
	"github.com/go-git/go-git/v5/plumbing/object"
)

// ArchiveFormat picks the on-the-wire encoding. tar.gz is the default for
// codeload/GitHub compatibility; zip is offered because some old tools (Windows
// installers, the `unzip` CLI) prefer it.
type ArchiveFormat int

const (
	ArchiveTarGz ArchiveFormat = iota
	ArchiveZip
)

// WriteArchive streams a snapshot of repo at ref to w. The tree is prefixed
// with `<name>-<shortSHA>/` to match GitHub's `codeload.github.com` output —
// most JS package managers (pnpm, npm, yarn) extract that wrapping directory
// and look for package.json one level down, so changing the prefix breaks
// `npm install <tarball-url>`.
//
// Resolves: branch, tag, full SHA, short SHA (>= 4 chars), HEAD.
// Returns: the resolved commit hash (full hex) and the time the commit was
// authored — useful for the caller to emit ETag + Last-Modified headers.
func (s *Service) WriteArchive(owner, name, ref string, format ArchiveFormat, w io.Writer) (plumbing.Hash, time.Time, error) {
	bare := s.Path(owner, name)
	repo, err := gogit.PlainOpen(bare)
	if err != nil {
		return plumbing.ZeroHash, time.Time{}, mapErr(err)
	}
	hash, err := resolveRef(repo, ref)
	if err != nil {
		return plumbing.ZeroHash, time.Time{}, err
	}
	commit, err := repo.CommitObject(hash)
	if err != nil {
		return plumbing.ZeroHash, time.Time{}, mapErr(err)
	}
	tree, err := commit.Tree()
	if err != nil {
		return plumbing.ZeroHash, time.Time{}, mapErr(err)
	}

	// Prefix dir: GitHub uses `<repo>-<short-sha>/`. Several JS tools rely on
	// it (pnpm reads the `name-` part to compute the install path); keep it.
	prefix := fmt.Sprintf("%s-%s", name, hash.String()[:7])
	mtime := commit.Author.When
	if mtime.IsZero() {
		mtime = time.Now().UTC()
	}

	switch format {
	case ArchiveTarGz:
		return hash, mtime, writeTarGz(tree, prefix, mtime, w)
	case ArchiveZip:
		return hash, mtime, writeZip(tree, prefix, mtime, w)
	}
	return plumbing.ZeroHash, time.Time{}, fmt.Errorf("git: unknown archive format")
}

// writeTarGz walks the tree and writes each blob as a tar entry through a
// gzip-compressing writer. Streamed: never buffers more than one blob at a
// time, so a GB-scale repo doesn't blow process memory.
func writeTarGz(tree *object.Tree, prefix string, mtime time.Time, w io.Writer) error {
	gz := gzip.NewWriter(w)
	defer gz.Close()
	tw := tar.NewWriter(gz)
	defer tw.Close()

	// Top-level directory entry — npm tar extractors expect it so they can
	// peel it off cleanly.
	if err := tw.WriteHeader(&tar.Header{
		Name:     prefix + "/",
		Mode:     0755,
		Typeflag: tar.TypeDir,
		ModTime:  mtime,
	}); err != nil {
		return err
	}

	return walkTree(tree, "", func(path string, entry object.TreeEntry, blob *object.Blob) error {
		full := filepath.ToSlash(filepath.Join(prefix, path))
		switch entry.Mode {
		case filemode.Symlink:
			// Symlinks: target is the blob content.
			target, err := readBlobString(blob)
			if err != nil {
				return err
			}
			return tw.WriteHeader(&tar.Header{
				Name:     full,
				Mode:     0o777,
				Typeflag: tar.TypeSymlink,
				Linkname: target,
				ModTime:  mtime,
			})
		case filemode.Dir:
			return tw.WriteHeader(&tar.Header{
				Name:     full + "/",
				Mode:     0o755,
				Typeflag: tar.TypeDir,
				ModTime:  mtime,
			})
		}
		mode := int64(0o644)
		if entry.Mode == filemode.Executable {
			mode = 0o755
		}
		if err := tw.WriteHeader(&tar.Header{
			Name:     full,
			Mode:     mode,
			Size:     blob.Size,
			Typeflag: tar.TypeReg,
			ModTime:  mtime,
		}); err != nil {
			return err
		}
		r, err := blob.Reader()
		if err != nil {
			return err
		}
		defer r.Close()
		_, err = io.Copy(tw, r)
		return err
	})
}

// writeZip is the parallel structure for zip output. Same prefix + same
// streaming model. zip.Writer has built-in deflate; no gzip outer wrapper.
func writeZip(tree *object.Tree, prefix string, mtime time.Time, w io.Writer) error {
	zw := zip.NewWriter(w)
	defer zw.Close()

	return walkTree(tree, "", func(path string, entry object.TreeEntry, blob *object.Blob) error {
		// zip is unhappy with empty directory entries; skip directories,
		// extractors recreate them from file paths.
		if entry.Mode == filemode.Dir {
			return nil
		}
		full := filepath.ToSlash(filepath.Join(prefix, path))
		// Symlinks: zip's official support is via unix mode in the external
		// attrs. Most ZIP extractors don't honor it; we write them as files
		// containing the link target, matching GitHub's `zipball` behavior.
		if entry.Mode == filemode.Symlink {
			target, err := readBlobString(blob)
			if err != nil {
				return err
			}
			f, err := zw.Create(full)
			if err != nil {
				return err
			}
			_, err = io.WriteString(f, target)
			return err
		}
		fh := &zip.FileHeader{Name: full, Method: zip.Deflate, Modified: mtime}
		if entry.Mode == filemode.Executable {
			// Stash unix executable mode in the external attrs (high 16 bits).
			fh.SetMode(0o755)
		} else {
			fh.SetMode(0o644)
		}
		f, err := zw.CreateHeader(fh)
		if err != nil {
			return err
		}
		r, err := blob.Reader()
		if err != nil {
			return err
		}
		defer r.Close()
		_, err = io.Copy(f, r)
		return err
	})
}

// walkTree recurses into subtrees in lexical order, invoking visit for each
// entry. The path passed to visit is relative to the root tree (no prefix);
// the caller prepends the archive prefix.
//
// We pass the resolved Blob to visit when entry is a file; nil for trees
// (the caller decides whether to emit a directory entry).
func walkTree(tree *object.Tree, base string, visit func(path string, entry object.TreeEntry, blob *object.Blob) error) error {
	// Sort entries for deterministic archive output — important so identical
	// repo snapshots produce byte-identical tarballs (ETag stays stable).
	entries := make([]object.TreeEntry, len(tree.Entries))
	copy(entries, tree.Entries)
	sortTreeEntries(entries)

	for _, e := range entries {
		path := e.Name
		if base != "" {
			path = base + "/" + e.Name
		}
		switch e.Mode {
		case filemode.Dir:
			sub, err := tree.Tree(e.Name)
			if err != nil {
				return fmt.Errorf("archive: subtree %s: %w", path, err)
			}
			if err := visit(path, e, nil); err != nil {
				return err
			}
			if err := walkTree(sub, path, visit); err != nil {
				return err
			}
		case filemode.Submodule:
			// Skip submodules — matches `git archive`'s default. A future
			// `?recurse=submodules` flag could expand them.
			continue
		default:
			blob, err := tree.TreeEntryFile(&e)
			if err != nil {
				return fmt.Errorf("archive: file %s: %w", path, err)
			}
			if err := visit(path, e, &blob.Blob); err != nil {
				return err
			}
		}
	}
	return nil
}

func sortTreeEntries(entries []object.TreeEntry) {
	// Lexicographic, dirs and files interleaved (matches git's own order).
	// We deliberately do NOT use git's native packfile ordering here — it
	// would be byte-identical to `git archive`, but reimplementing that
	// ordering across versions is fragile. Lexicographic is stable across
	// upgrades.
	for i := 1; i < len(entries); i++ {
		for j := i; j > 0 && entries[j-1].Name > entries[j].Name; j-- {
			entries[j-1], entries[j] = entries[j], entries[j-1]
		}
	}
}

func readBlobString(b *object.Blob) (string, error) {
	r, err := b.Reader()
	if err != nil {
		return "", err
	}
	defer r.Close()
	data, err := io.ReadAll(r)
	if err != nil {
		return "", err
	}
	return strings.TrimRight(string(data), "\x00"), nil
}
