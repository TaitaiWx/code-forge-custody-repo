package ci

import (
	"archive/tar"
	"compress/gzip"
	"context"
	"crypto/rand"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path"
	"path/filepath"
	"sort"
	"strings"
)

const (
	MaxWorkflowCacheBytes = 512 << 20
	maxExpandedCacheBytes = 1 << 30
	maxCacheTarBytes      = maxExpandedCacheBytes + (64 << 20)
	maxCacheEntries       = 100_000
)

type cachePath struct {
	volume string
	name   string
}

func (p cachePath) archiveName() string { return p.volume + "/" + p.name }

func parseCachePaths(value string) ([]cachePath, error) {
	var paths []cachePath
	for raw := range strings.SplitSeq(value, "\n") {
		name := strings.TrimSpace(raw)
		if name == "" {
			continue
		}
		volume := "work"
		if relative, ok := strings.CutPrefix(name, "~/"); ok {
			volume, name = "home", relative
		}
		name = strings.TrimSuffix(strings.TrimPrefix(name, "./"), "/")
		if !validCachePath(name) || name == "~" || strings.ContainsAny(name, "*?[") {
			return nil, errors.New("cache paths must name files or directories under the workspace or job home")
		}
		paths = append(paths, cachePath{volume: volume, name: name})
	}
	if len(paths) == 0 || len(paths) > 128 {
		return nil, errors.New("expected 1 to 128 cache paths")
	}
	sort.Slice(paths, func(i, j int) bool { return paths[i].archiveName() < paths[j].archiveName() })
	return paths, nil
}

func validCachePath(name string) bool {
	if len(name) > 4096 || strings.Count(name, "/") > 64 || name == "." || !fs.ValidPath(name) ||
		strings.ContainsAny(name, "\\\x00\r\n") {
		return false
	}
	for component := range strings.SplitSeq(name, "/") {
		if strings.EqualFold(component, ".git") || strings.HasPrefix(component, ".forge-cache-home-") {
			return false
		}
	}
	return true
}

type cacheArchiveWriter struct {
	io.Writer
	left int64
}

func (w *cacheArchiveWriter) Write(p []byte) (int, error) {
	if int64(len(p)) > w.left {
		return 0, errors.New("compressed cache exceeds 512 MiB")
	}
	n, err := w.Writer.Write(p)
	w.left -= int64(n)
	return n, err
}

func packCache(ctx context.Context, dst io.Writer, workspace, home string, paths []cachePath) (bool, error) {
	gz := gzip.NewWriter(&cacheArchiveWriter{Writer: dst, left: MaxWorkflowCacheBytes})
	archive := tar.NewWriter(gz)
	seen := map[string]bool{}
	var size int64
	for _, target := range paths {
		err := packCachePath(ctx, archive, workspace, home, target, seen, &size)
		if err != nil {
			return false, errors.Join(err, archive.Close(), gz.Close())
		}
	}
	return len(seen) != 0, errors.Join(archive.Close(), gz.Close())
}

func packCachePath(ctx context.Context, archive *tar.Writer, workspace, home string, target cachePath, seen map[string]bool, size *int64) error {
	root, err := openCacheVolume(workspace, home, target.volume)
	if err != nil {
		return err
	}
	defer root.Close()
	if err := cacheDirectory(root, path.Dir(target.name), false); errors.Is(err, os.ErrNotExist) {
		return nil
	} else if err != nil {
		return err
	}
	initial, err := root.Lstat(target.name)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil || (!initial.IsDir() && !initial.Mode().IsRegular()) {
		return errors.New("cache target is not a regular file or directory")
	}
	return fs.WalkDir(root.FS(), target.name, func(name string, entry fs.DirEntry, walkErr error) error {
		if walkErr != nil {
			return walkErr
		}
		if err := ctx.Err(); err != nil {
			return err
		}
		if !validCachePath(name) {
			if entry.IsDir() {
				return fs.SkipDir
			}
			return nil
		}
		archiveName := target.volume + "/" + name
		if seen[archiveName] || (!entry.IsDir() && !entry.Type().IsRegular()) {
			return nil
		}
		info, err := entry.Info()
		if err != nil {
			return err
		}
		if len(seen) >= maxCacheEntries || info.Size() > maxExpandedCacheBytes-*size {
			return errors.New("workflow cache exceeds its size or file count limit")
		}
		header, err := tar.FileInfoHeader(info, "")
		if err != nil {
			return err
		}
		header.Name, header.Mode = archiveName, int64(info.Mode().Perm())
		if err := archive.WriteHeader(header); err != nil {
			return err
		}
		seen[archiveName] = true
		*size += header.Size
		if info.IsDir() {
			return nil
		}
		file, err := root.Open(name)
		if err != nil {
			return err
		}
		defer file.Close()
		current, err := file.Stat()
		if err != nil || !current.Mode().IsRegular() || !os.SameFile(info, current) {
			return errors.New("cache file changed while packing")
		}
		_, err = io.CopyN(archive, cacheContextReader{ctx, file}, header.Size)
		return err
	})
}

func unpackCache(ctx context.Context, src io.ReadSeeker, workspace, home string, paths []cachePath) error {
	volumes := make(map[string]*os.Root, 2)
	defer func() {
		for _, root := range volumes {
			_ = root.Close()
		}
	}()
	openVolume := func(volume string) (*os.Root, error) {
		root := volumes[volume]
		if root == nil {
			var err error
			root, err = openCacheVolume(workspace, home, volume)
			if err != nil {
				return nil, err
			}
			volumes[volume] = root
		}
		return root, nil
	}
	// Check archive members and existing destination paths before writing.
	if err := walkCacheArchive(ctx, src, paths, true, func(header *tar.Header, _ io.Reader) error {
		volume, name, _ := strings.Cut(header.Name, "/")
		root, err := openVolume(volume)
		if err != nil {
			return err
		}
		if header.Typeflag == tar.TypeDir {
			err := cacheDirectory(root, name, false)
			if errors.Is(err, os.ErrNotExist) {
				return nil
			}
			return err
		}
		if err := cacheDirectory(root, path.Dir(name), false); err != nil {
			if errors.Is(err, os.ErrNotExist) {
				return nil
			}
			return err
		}
		file, err := root.Lstat(name)
		if errors.Is(err, os.ErrNotExist) {
			return nil
		}
		if err != nil || !file.Mode().IsRegular() {
			return errors.New("cache destination is not a regular file")
		}
		return nil
	}); err != nil {
		return err
	}
	if _, err := src.Seek(0, io.SeekStart); err != nil {
		return err
	}
	return walkCacheArchive(ctx, src, paths, false, func(header *tar.Header, data io.Reader) error {
		volume, name, _ := strings.Cut(header.Name, "/")
		root, err := openVolume(volume)
		if err != nil {
			return err
		}
		if header.Typeflag == tar.TypeDir {
			return cacheDirectory(root, name, true)
		}
		if err := cacheDirectory(root, path.Dir(name), true); err != nil {
			return err
		}
		tmp := path.Join(path.Dir(name), ".forge-cache-"+rand.Text())
		file, err := root.OpenFile(tmp, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
		if err != nil {
			return err
		}
		defer func() { _ = root.Remove(tmp) }()
		_, copyErr := io.CopyN(file, cacheContextReader{ctx, data}, header.Size)
		if err := errors.Join(copyErr, file.Chmod(os.FileMode(header.Mode).Perm()), file.Close()); err != nil {
			return err
		}
		return root.Rename(tmp, name)
	})
}

func walkCacheArchive(ctx context.Context, source io.Reader, paths []cachePath, validate bool, visit func(*tar.Header, io.Reader) error) error {
	gz, err := gzip.NewReader(cacheContextReader{ctx, source})
	if err != nil {
		return err
	}
	defer gz.Close()
	expanded := &io.LimitedReader{R: gz, N: maxCacheTarBytes + 1}
	archive := tar.NewReader(expanded)
	var members map[string]byte
	if validate {
		members = make(map[string]byte)
	}
	var count int
	var size int64
	for {
		header, err := archive.Next()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			return err
		}
		count++
		if count > maxCacheEntries || header.Size < 0 || header.Size > maxExpandedCacheBytes-size {
			return errors.New("workflow cache exceeds its size or file count limit")
		}
		if (header.Typeflag != tar.TypeDir && header.Typeflag != tar.TypeReg) ||
			!validCachePath(header.Name) || !cacheMemberAllowed(header.Name, paths) {
			return errors.New("archive contains a file outside the requested cache paths or an unsupported file type")
		}
		size += header.Size
		if members != nil {
			if _, exists := members[header.Name]; exists {
				return errors.New("workflow cache contains duplicate files")
			}
			members[header.Name] = header.Typeflag
		}
		if err := visit(header, archive); err != nil {
			return err
		}
	}
	for name := range members {
		for parent := path.Dir(name); parent != "."; parent = path.Dir(parent) {
			if kind, ok := members[parent]; ok && kind != tar.TypeDir {
				return errors.New("workflow cache path has a file as a parent")
			}
		}
	}
	if n, err := io.Copy(io.Discard, io.LimitReader(expanded, 1025)); n > 1024 || err != nil || expanded.N == 0 {
		return errors.New("invalid workflow cache archive footer")
	}
	return nil
}

func cacheMemberAllowed(name string, paths []cachePath) bool {
	for _, target := range paths {
		if prefix := target.archiveName(); name == prefix || strings.HasPrefix(name, prefix+"/") {
			return true
		}
	}
	return false
}

func openCacheVolume(workspace, home, volume string) (*os.Root, error) {
	switch volume {
	case "work":
		return os.OpenRoot(workspace)
	case "home":
		if home != "" {
			relative, err := filepath.Rel(workspace, home)
			if err != nil || relative != filepath.Base(relative) || !strings.HasPrefix(relative, ".forge-cache-home-") {
				return nil, errors.New("invalid job home")
			}
			root, err := os.OpenRoot(workspace)
			if err != nil {
				return nil, err
			}
			defer root.Close()
			info, err := root.Lstat(relative)
			if err != nil || !info.IsDir() {
				return nil, errors.New("job home is not a directory")
			}
			return root.OpenRoot(relative)
		}
	}
	return nil, fmt.Errorf("cache volume %q unavailable", volume)
}

func cacheDirectory(root *os.Root, dir string, create bool) error {
	if dir == "." {
		return nil
	}
	current := ""
	for element := range strings.SplitSeq(dir, "/") {
		current = path.Join(current, element)
		info, err := root.Lstat(current)
		if errors.Is(err, os.ErrNotExist) {
			if !create {
				return err
			}
			if err := root.Mkdir(current, 0o755); err != nil {
				return err
			}
			continue
		}
		if err != nil || !info.IsDir() {
			return errors.New("cache destination parent is not a directory")
		}
	}
	return nil
}

type cacheContextReader struct {
	ctx context.Context
	io.Reader
}

func (r cacheContextReader) Read(p []byte) (int, error) {
	if err := r.ctx.Err(); err != nil {
		return 0, err
	}
	return r.Reader.Read(p)
}
