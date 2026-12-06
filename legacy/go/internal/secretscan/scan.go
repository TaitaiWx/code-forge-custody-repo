// Package secretscan detects selected credential formats in Git objects.
// Reports carry only rule names, object IDs, object types and line numbers.
package secretscan

import (
	"bufio"
	"bytes"
	"context"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
)

const (
	maxObjects     = 20_000
	maxObjectBytes = 16 << 20
	maxScanBytes   = 128 << 20
	maxFindings    = 20
)

var ErrLimit = errors.New("secret scan exceeded its limits")

type Finding struct {
	Rule   string `json:"rule"`
	Object string `json:"object,omitempty"`
	Kind   string `json:"kind"`
	Line   int    `json:"line"`
}

type Result struct {
	Findings []Finding `json:"findings"`
	Complete bool      `json:"complete"`
}

type rule struct {
	id      string
	pattern *regexp.Regexp
}

var rules = []rule{
	{"private-key", regexp.MustCompile(`(?:-----BEGIN (?:RSA |DSA |EC |OPENSSH |ENCRYPTED )?PRIVATE KEY-----|-----BEGIN PGP PRIVATE KEY BLOCK-----)(?:\r?\n|\\n)(?:(?:Proc-Type:[^\r\n]{1,80}|DEK-Info:[^\r\n]{1,120})\r?\n|\r?\n){0,3}[ \t]*[A-Za-z0-9+/=]{20,}`)},
	{"forge-token", regexp.MustCompile(`(?:^|[^A-Za-z0-9_-])(forged_pat_[A-Za-z0-9_-]{32})(?:$|[^A-Za-z0-9_-])`)},
	{"github-token", regexp.MustCompile(`(?:^|[^A-Za-z0-9_])(gh[pousr]_[A-Za-z0-9]{36}|github_pat_[A-Za-z0-9_]{82})(?:$|[^A-Za-z0-9_])`)},
	{"gitlab-token", regexp.MustCompile(`(?:^|[^A-Za-z0-9_-])(glpat-[A-Za-z0-9_-]{20})(?:$|[^A-Za-z0-9_-])`)},
	{"slack-token", regexp.MustCompile(`(?:^|[^A-Za-z0-9-])(xox[baprs]-[0-9]{9,15}-[0-9]{9,15}-[A-Za-z0-9-]{16,})(?:$|[^A-Za-z0-9-])`)},
	{"aws-secret-access-key", regexp.MustCompile(`(?i)aws_secret_access_key[ \t"']{0,8}[:=][ \t"']{0,8}([A-Za-z0-9/+=]{40})(?:$|[^A-Za-z0-9/+=])`)},
}

// CheckTexts checks content before a web edit is staged.
func CheckTexts(content, message string) (Result, error) {
	result := Result{Findings: []Finding{}}
	if len(content)+len(message) > maxObjectBytes {
		return result, ErrLimit
	}
	if finding, ok := scanText("blob", []byte(content)); ok {
		result.Findings = append(result.Findings, finding)
	}
	if finding, ok := scanText("commit", []byte(message)); ok {
		result.Findings = append(result.Findings, finding)
	}
	result.Complete = true
	return result, nil
}

func scanText(kind string, data []byte) (Finding, bool) {
	var best Finding
	first := len(data) + 1
	for _, rule := range rules {
		match := rule.pattern.FindSubmatchIndex(data)
		if match == nil {
			continue
		}
		pos := match[0]
		if len(match) >= 4 && match[2] >= 0 {
			pos = match[2]
		}
		if pos < first {
			first = pos
			best = Finding{Rule: rule.id, Kind: kind, Line: bytes.Count(data[:pos], []byte{'\n'}) + 1}
		}
	}
	return best, best.Rule != ""
}

// CheckPush visits objects reachable from the incoming tips, excluding
// objects already reachable from a branch or tag in this repository.
func CheckPush(ctx context.Context, repoPath, quarantine string, tips []string) (Result, error) {
	if len(tips) == 0 {
		return Result{Findings: []Finding{}, Complete: true}, nil
	}
	for _, id := range tips {
		if !ObjectID(id) {
			return Result{}, errors.New("invalid Git object ID")
		}
	}
	return scan(ctx, repoPath, quarantine, tips)
}

// CheckHistory scans the history reachable from the repository's branches and tags.
func CheckHistory(ctx context.Context, repoPath string) (Result, error) {
	return scan(ctx, repoPath, "", nil)
}

// CheckFork scans a pinned fork tip against the destination's refs before
// fetching the object into the destination.
func CheckFork(ctx context.Context, destination, source, tip string) (Result, error) {
	if !ObjectID(tip) {
		return Result{}, errors.New("invalid Git object ID")
	}
	env, err := scanEnvironment(destination, "")
	if err != nil {
		return Result{}, err
	}
	sourceObjects, err := filepath.Abs(filepath.Join(source, "objects"))
	if err != nil {
		return Result{}, err
	}
	env = append(env, "GIT_ALTERNATE_OBJECT_DIRECTORIES="+strconv.Quote(sourceObjects))
	return scanObjects(ctx, destination, env, []string{tip})
}

func ObjectID(id string) bool {
	if len(id) != 40 && len(id) != 64 {
		return false
	}
	_, err := hex.DecodeString(id)
	return err == nil
}

func scan(ctx context.Context, repoPath, quarantine string, tips []string) (Result, error) {
	env, err := scanEnvironment(repoPath, quarantine)
	if err != nil {
		return Result{}, err
	}
	return scanObjects(ctx, repoPath, env, tips)
}

func scanObjects(ctx context.Context, repoPath string, env []string, tips []string) (Result, error) {
	result := Result{Findings: []Finding{}}
	args := []string{"rev-list", "--objects", "--no-object-names", "--branches", "--tags"}
	if tips != nil {
		args = []string{"rev-list", "--objects", "--no-object-names", "--stdin", "--not", "--branches", "--tags"}
	}
	cmd := gitCommand(ctx, repoPath, env, args...)
	if tips != nil {
		cmd.Stdin = strings.NewReader(strings.Join(tips, "\n") + "\n")
	}
	ids, err := collectObjects(cmd)
	if err != nil && !errors.Is(err, ErrLimit) {
		return result, err
	}
	walkErr := err
	cmd = gitCommand(ctx, repoPath, env, "cat-file", "--batch")
	cmd.Stdin = bytes.NewReader(ids)
	err = inspectObjects(cmd, &result)
	if err == nil {
		err = walkErr
	}
	result.Complete = err == nil
	return result, err
}

func gitCommand(ctx context.Context, repoPath string, env []string, args ...string) *exec.Cmd {
	cmd := exec.CommandContext(ctx, "git", append([]string{"--no-replace-objects", "--git-dir", repoPath}, args...)...)
	cmd.Env = env
	return cmd
}

func scanEnvironment(repoPath, quarantine string) ([]string, error) {
	env := []string{"PATH=" + os.Getenv("PATH"), "GIT_CONFIG_NOSYSTEM=1", "GIT_CONFIG_GLOBAL=" + os.DevNull}
	if quarantine == "" {
		return env, nil
	}
	objects, err := filepath.Abs(filepath.Join(repoPath, "objects"))
	if err != nil {
		return nil, err
	}
	objects, err = filepath.EvalSymlinks(objects)
	if err != nil {
		return nil, err
	}
	name := filepath.Base(quarantine)
	resolved, err := filepath.EvalSymlinks(quarantine)
	if err != nil || !filepath.IsAbs(quarantine) || !strings.HasPrefix(name, "tmp_objdir-incoming-") ||
		resolved != filepath.Join(objects, name) {
		return nil, errors.New("invalid Git quarantine")
	}
	info, err := os.Stat(resolved)
	if err != nil || !info.IsDir() {
		return nil, errors.New("invalid Git quarantine")
	}
	return append(env, "GIT_OBJECT_DIRECTORY="+resolved, "GIT_ALTERNATE_OBJECT_DIRECTORIES="+strconv.Quote(objects)), nil
}

func collectObjects(cmd *exec.Cmd) ([]byte, error) {
	var ids bytes.Buffer
	err := gitOutput(cmd, func(r *bufio.Reader) error {
		scanner := bufio.NewScanner(r)
		scanner.Buffer(make([]byte, 128), 128)
		for count := 0; scanner.Scan(); count++ {
			if count >= maxObjects {
				return ErrLimit
			}
			if !ObjectID(scanner.Text()) {
				return errors.New("invalid Git traversal response")
			}
			ids.Write(scanner.Bytes())
			ids.WriteByte('\n')
		}
		return scanner.Err()
	})
	return ids.Bytes(), err
}

func inspectObjects(cmd *exec.Cmd, result *Result) error {
	return gitOutput(cmd, func(r *bufio.Reader) error {
		var total int64
		for {
			header, err := r.ReadString('\n')
			if errors.Is(err, io.EOF) && header == "" {
				return nil
			}
			if err != nil {
				return err
			}
			fields := strings.Fields(header)
			if len(fields) != 3 || !ObjectID(fields[0]) {
				return errors.New("invalid Git object response")
			}
			size, err := strconv.ParseInt(fields[2], 10, 64)
			if err != nil || size < 0 {
				return errors.New("invalid Git object size")
			}
			total += size
			if size > maxObjectBytes || total > maxScanBytes {
				return ErrLimit
			}
			if err := inspectObject(r, fields[0], fields[1], size, result); err != nil {
				return err
			}
			if len(result.Findings) >= maxFindings {
				return ErrLimit
			}
		}
	})
}

func inspectObject(r *bufio.Reader, id, kind string, size int64, result *Result) error {
	switch kind {
	case "tree":
		if _, err := io.CopyN(io.Discard, r, size); err != nil {
			return err
		}
	case "blob", "commit", "tag":
		payload := make([]byte, size)
		if _, err := io.ReadFull(r, payload); err != nil {
			return err
		}
		if match, ok := scanText(kind, payload); ok {
			match.Object = id
			result.Findings = append(result.Findings, match)
		}
	default:
		return errors.New("invalid Git object type")
	}
	if delimiter, err := r.ReadByte(); err != nil || delimiter != '\n' {
		return errors.New("invalid Git object delimiter")
	}
	return nil
}

func gitOutput(cmd *exec.Cmd, read func(*bufio.Reader) error) error {
	pipe, err := cmd.StdoutPipe()
	if err != nil {
		return err
	}
	if err := cmd.Start(); err != nil {
		return err
	}
	err = read(bufio.NewReader(pipe))
	if err != nil {
		_ = cmd.Process.Kill()
	}
	wait := cmd.Wait()
	if err != nil {
		return err
	}
	if wait != nil {
		// Stderr can contain names or content submitted by the pusher.
		return fmt.Errorf("Git object scan failed: %w", wait)
	}
	return nil
}
