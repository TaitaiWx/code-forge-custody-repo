package secretscan

import (
	"bufio"
	"context"
	"errors"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
)

const (
	historyManifestName = "forged-secret-history-"
	historyManifestTemp = ".forged-secret-history-"
	historyHeaderBytes  = 2
	historyRefPrefix    = "refs/forged/secret-history/"
	historyBatchObjects = 1024
	historyBatchBytes   = 32 << 20
)

var errHistoryManifest = errors.New("invalid Git history scan manifest")
var errHistoryObject = errors.New("invalid Git history scan object response")

type HistoryBatch struct {
	Total    int64
	Checked  int64
	Skipped  int64
	Findings []Finding
}

type HistorySnapshot struct {
	Total   int64
	Shallow bool
}

// PrepareHistory records one worklist for the branch and tag tips visible
// at the start of the run. Internal refs keep those objects reachable even
// when a branch moves or is deleted while a scan is in progress.
func PrepareHistory(ctx context.Context, repo string, generation int64) (HistorySnapshot, error) {
	manifest, err := openHistoryManifest(repo, generation)
	if err == nil {
		return manifest.HistorySnapshot, manifest.file.Close()
	}
	if !errors.Is(err, os.ErrNotExist) {
		return HistorySnapshot{}, err
	}
	if err := ClearHistory(ctx, repo); err != nil {
		return HistorySnapshot{}, err
	}
	state, err := historyGit(ctx, repo, "rev-parse", "--is-shallow-repository").Output()
	if err != nil {
		return HistorySnapshot{}, err
	}
	header := "0\n"
	switch string(state) {
	case "true\n":
		header = "1\n"
	case "false\n":
	default:
		return HistorySnapshot{}, errHistoryManifest
	}
	tips, err := historyTips(ctx, repo, "refs/heads/", "refs/tags/")
	if err != nil {
		return HistorySnapshot{}, err
	}
	if err := updateHistoryRefs(ctx, repo, tips, true); err != nil {
		return HistorySnapshot{}, err
	}
	f, err := os.CreateTemp(repo, historyManifestTemp)
	if err != nil {
		return HistorySnapshot{}, err
	}
	defer os.Remove(f.Name())
	defer f.Close()
	if _, err := f.WriteString(header); err != nil {
		return HistorySnapshot{}, err
	}
	if len(tips) != 0 {
		cmd := historyGit(ctx, repo, "rev-list", "--objects", "--no-object-names", "--stdin")
		cmd.Stdin = strings.NewReader(strings.Join(tips, "\n") + "\n")
		cmd.Stdout = f
		var warnings gitWarnings
		cmd.Stderr = &warnings
		if err := cmd.Run(); err != nil {
			return HistorySnapshot{}, err
		}
		if warnings {
			return HistorySnapshot{}, errors.New("Git could not enumerate all history objects")
		}
	}
	if err := f.Sync(); err != nil {
		return HistorySnapshot{}, err
	}
	if err := f.Close(); err != nil {
		return HistorySnapshot{}, err
	}
	if err := os.Rename(f.Name(), historyManifestPath(repo, generation)); err != nil {
		return HistorySnapshot{}, err
	}
	manifest, err = openHistoryManifest(repo, generation)
	if err != nil {
		return HistorySnapshot{}, err
	}
	return manifest.HistorySnapshot, manifest.file.Close()
}

// ScanHistoryBatch resumes at the persisted object count. It determines object
// sizes before opening contents so a large blob cannot prevent processing
// later objects or force a whole-object allocation.
func ScanHistoryBatch(ctx context.Context, repo string, generation, checked int64) (HistoryBatch, error) {
	batch := HistoryBatch{Checked: checked, Findings: []Finding{}}
	manifest, err := openHistoryManifest(repo, generation)
	if err != nil {
		return batch, err
	}
	defer manifest.file.Close()
	total, width := manifest.Total, manifest.width
	batch.Total = total
	if checked < 0 || checked > total {
		return batch, errHistoryManifest
	}
	remaining := min(total-checked, historyBatchObjects)
	if remaining == 0 {
		return batch, nil
	}
	raw := make([]byte, remaining*width)
	if _, err := manifest.file.ReadAt(raw, historyHeaderBytes+checked*width); err != nil {
		return batch, err
	}
	ids := strings.Split(strings.TrimSuffix(string(raw), "\n"), "\n")
	for _, id := range ids {
		if int64(len(id))+1 != width || !ObjectID(id) {
			return batch, errHistoryManifest
		}
	}
	objects, err := readHistoryObjects(ctx, repo, ids)
	if err != nil {
		return batch, err
	}
	var selected []historyObject
	var bytes int64
	for _, obj := range objects {
		switch {
		case obj.kind == "tree":
		case obj.size > maxObjectBytes:
			batch.Skipped++
		default:
			if bytes+obj.size > historyBatchBytes {
				batch.Findings, err = inspectHistoryObjects(ctx, repo, selected)
				return batch, err
			}
			selected = append(selected, obj)
			bytes += obj.size
		}
		batch.Checked++
	}
	batch.Findings, err = inspectHistoryObjects(ctx, repo, selected)
	return batch, err
}

// ClearHistory is idempotent. It removes only the scanner's own worklist and
// references, including temporary files left by a stopped process.
func ClearHistory(ctx context.Context, repo string) error {
	entries, err := os.ReadDir(repo)
	if err != nil {
		return err
	}
	for _, entry := range entries {
		if !strings.HasPrefix(entry.Name(), historyManifestName) && !strings.HasPrefix(entry.Name(), historyManifestTemp) {
			continue
		}
		if err := os.Remove(filepath.Join(repo, entry.Name())); err != nil && !errors.Is(err, os.ErrNotExist) {
			return err
		}
	}
	tips, err := historyTips(ctx, repo, historyRefPrefix)
	if err != nil {
		return err
	}
	return updateHistoryRefs(ctx, repo, tips, false)
}

func historyManifestPath(repo string, generation int64) string {
	return filepath.Join(repo, historyManifestName+strconv.FormatInt(generation, 10))
}

type historyManifest struct {
	HistorySnapshot
	file  *os.File
	width int64
}

func openHistoryManifest(repo string, generation int64) (historyManifest, error) {
	f, err := os.Open(historyManifestPath(repo, generation))
	if err != nil {
		return historyManifest{}, err
	}
	info, err := f.Stat()
	if err == nil && info.Mode().IsRegular() {
		reader := bufio.NewReaderSize(f, 128)
		header, err := reader.ReadSlice('\n')
		if err == nil && (string(header) == "0\n" || string(header) == "1\n") {
			found := historyManifest{HistorySnapshot: HistorySnapshot{Shallow: string(header) == "1\n"}, file: f}
			bytes := info.Size() - historyHeaderBytes
			if bytes == 0 {
				return found, nil
			}
			first, err := reader.ReadSlice('\n')
			width := int64(len(first))
			if err == nil && ObjectID(string(first[:width-1])) && bytes%width == 0 {
				found.Total, found.width = bytes/width, width
				return found, nil
			}
		}
	}
	_ = f.Close()
	return historyManifest{}, errHistoryManifest
}

func historyGit(ctx context.Context, repo string, args ...string) *exec.Cmd {
	env, _ := scanEnvironment(repo, "")
	return gitCommand(ctx, repo, env, append([]string{"-c", "core.hooksPath=" + os.DevNull, "-c", "core.logAllRefUpdates=false"}, args...)...)
}

func historyTips(ctx context.Context, repo string, refs ...string) ([]string, error) {
	args := append([]string{"for-each-ref", "--format=%(objectname)", "--sort=objectname"}, refs...)
	var tips []string
	cmd := historyGit(ctx, repo, args...)
	var warnings gitWarnings
	cmd.Stderr = &warnings
	err := gitOutput(cmd, func(r *bufio.Reader) error {
		s := bufio.NewScanner(r)
		s.Buffer(make([]byte, 128), 128)
		for s.Scan() {
			id := s.Text()
			if !ObjectID(id) {
				return errHistoryObject
			}
			if len(tips) == 0 || tips[len(tips)-1] != id {
				tips = append(tips, id)
			}
		}
		return s.Err()
	})
	if err == nil && warnings {
		err = errors.New("Git could not read all history refs")
	}
	return tips, err
}

type gitWarnings bool

func (w *gitWarnings) Write(data []byte) (int, error) {
	if len(data) != 0 {
		*w = true
	}
	return len(data), nil
}

func updateHistoryRefs(ctx context.Context, repo string, tips []string, create bool) error {
	if len(tips) == 0 {
		return nil
	}
	var updates strings.Builder
	for _, id := range tips {
		if create {
			updates.WriteString("create " + historyRefPrefix + id + " " + id + "\n")
		} else {
			updates.WriteString("delete " + historyRefPrefix + id + " " + id + "\n")
		}
	}
	cmd := historyGit(ctx, repo, "update-ref", "--stdin")
	cmd.Stdin = strings.NewReader(updates.String())
	return cmd.Run()
}

type historyObject struct {
	id, kind string
	size     int64
}

func readHistoryObjects(ctx context.Context, repo string, ids []string) ([]historyObject, error) {
	cmd := historyGit(ctx, repo, "cat-file", "--batch-check")
	cmd.Stdin = strings.NewReader(strings.Join(ids, "\n") + "\n")
	objects := make([]historyObject, 0, len(ids))
	err := gitOutput(cmd, func(r *bufio.Reader) error {
		for _, id := range ids {
			object, err := readHistoryHeader(r, id)
			if err != nil {
				return err
			}
			objects = append(objects, object)
		}
		_, err := r.ReadByte()
		if !errors.Is(err, io.EOF) {
			return errHistoryObject
		}
		return nil
	})
	return objects, err
}

func inspectHistoryObjects(ctx context.Context, repo string, objects []historyObject) ([]Finding, error) {
	result := Result{Findings: []Finding{}}
	if len(objects) == 0 {
		return result.Findings, nil
	}
	var ids strings.Builder
	for _, object := range objects {
		ids.WriteString(object.id + "\n")
	}
	cmd := historyGit(ctx, repo, "cat-file", "--batch")
	cmd.Stdin = strings.NewReader(ids.String())
	err := gitOutput(cmd, func(r *bufio.Reader) error {
		for _, expected := range objects {
			if err := ctx.Err(); err != nil {
				return err
			}
			got, err := readHistoryHeader(r, expected.id)
			if err != nil || got != expected {
				return errHistoryObject
			}
			if err := inspectObject(r, got.id, got.kind, got.size, &result); err != nil {
				return err
			}
		}
		_, err := r.ReadByte()
		if !errors.Is(err, io.EOF) {
			return errHistoryObject
		}
		return nil
	})
	return result.Findings, err
}

func readHistoryHeader(r *bufio.Reader, id string) (historyObject, error) {
	header, err := r.ReadSlice('\n')
	if err != nil {
		return historyObject{}, err
	}
	fields := strings.Fields(string(header))
	if len(fields) != 3 || fields[0] != id {
		return historyObject{}, errHistoryObject
	}
	switch fields[1] {
	case "tree", "blob", "tag", "commit":
	default:
		return historyObject{}, errHistoryObject
	}
	size, err := strconv.ParseInt(fields[2], 10, 64)
	if err != nil || size < 0 {
		return historyObject{}, errHistoryObject
	}
	return historyObject{id: id, kind: fields[1], size: size}, nil
}
