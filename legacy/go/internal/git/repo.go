// Package git wraps go-git for our repo storage and read operations.
// All repos live as bare git repositories under <reposDir>/<owner>/<name>.git.
package git

import (
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"

	gogit "github.com/go-git/go-git/v5"
	"github.com/go-git/go-git/v5/plumbing"
	"github.com/go-git/go-git/v5/plumbing/object"
)

var ErrNotFound = errors.New("git: not found")

// Service is the read-side wrapper for repositories on disk.
type Service struct {
	root string // <data_dir>/repos
}

func New(reposRoot string) *Service { return &Service{root: reposRoot} }

func (s *Service) Path(owner, name string) string {
	return filepath.Join(s.root, owner, name+".git")
}

// RootDir returns the repos root directory (e.g. <data_dir>/repos).
func (s *Service) RootDir() string { return s.root }

// AdvertisedDefaultBranch reads the branch Git clients see as the remote HEAD.
func (s *Service) AdvertisedDefaultBranch(owner, name string) (string, error) {
	data, err := os.ReadFile(filepath.Join(s.Path(owner, name), "HEAD"))
	if err != nil {
		return "", err
	}
	branch, symbolic := strings.CutPrefix(strings.TrimSpace(string(data)), "ref: refs/heads/")
	if !symbolic || plumbing.NewBranchReferenceName(branch).Validate() != nil {
		return "", nil
	}
	return branch, nil
}

// IsEmpty reports whether the repo has zero refs / commits — i.e. nobody has
// pushed yet. Used by the empty-repo onboarding view.
func (s *Service) IsEmpty(owner, name string) (bool, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return false, mapErr(err)
	}
	iter, err := repo.Branches()
	if err != nil {
		return false, err
	}
	hasAny := false
	_ = iter.ForEach(func(_ *plumbing.Reference) error {
		hasAny = true
		return nil
	})
	return !hasAny, nil
}

// Init creates a bare repository for <owner>/<name>. Idempotent: returns nil if it already exists.
// Sets HEAD to refs/heads/<defaultBranch> so an empty repo plus a fresh push to that
// branch lands at HEAD without manual config. Also installs the pre-receive hook
// for branch protection enforcement.
func (s *Service) Init(owner, name, defaultBranch string) error {
	path := s.Path(owner, name)
	if _, err := os.Stat(path); errors.Is(err, os.ErrNotExist) {
		return s.InitNew(owner, name, defaultBranch)
	} else if err != nil {
		return err
	}
	return s.WriteReceiveHooks(path)
}

// InitNew refuses any existing directory, including incomplete imports or a
// directory already published for a different catalog record.
func (s *Service) InitNew(owner, name, defaultBranch string) error {
	if defaultBranch == "" {
		defaultBranch = "main"
	}
	path := s.Path(owner, name)
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	if _, err := os.Lstat(s.WikiPath(owner, name)); !errors.Is(err, os.ErrNotExist) {
		if err == nil {
			return fmt.Errorf("repository wiki directory already exists: %w", os.ErrExist)
		}
		return err
	}
	if err := os.Mkdir(path, 0o700); err != nil {
		return err
	}
	if err := s.initializeBare(path, defaultBranch); err != nil {
		_ = os.RemoveAll(path)
		return err
	}
	return nil
}

func (s *Service) initializeBare(path, defaultBranch string) error {
	repo, err := gogit.PlainInit(path, true)
	if err != nil {
		return fmt.Errorf("plain init: %w", err)
	}
	headRef := plumbing.NewSymbolicReference(plumbing.HEAD, plumbing.NewBranchReferenceName(defaultBranch))
	if err := repo.Storer.SetReference(headRef); err != nil {
		return fmt.Errorf("set HEAD: %w", err)
	}
	return s.WriteReceiveHooks(path)
}

// WriteReceiveHooks installs the push policy and journal hooks.
func (s *Service) WriteReceiveHooks(repoPath string) error {
	if err := s.WritePreReceiveHook(repoPath); err != nil {
		return err
	}
	return writeHook(repoPath, "reference-transaction", referenceTransactionHook)
}

// EnsureReferenceTransactionHook repairs the journal hook before allowing a write.
func EnsureReferenceTransactionHook(repoPath string) error {
	return ensureExecutableHook(repoPath, "reference-transaction", referenceTransactionHook)
}

// EnsurePreReceiveHook restores the policy hook if an import or restore omitted it.
func EnsurePreReceiveHook(repoPath string) error {
	return ensureExecutableHook(repoPath, "pre-receive", PreReceiveHookScript)
}

// EnsureManagedPreReceiveHook requires the Forge hook for protected pushes.
// It upgrades earlier managed versions and preserves operator-installed hooks.
func EnsureManagedPreReceiveHook(repoPath string) error {
	path := filepath.Join(repoPath, "hooks", "pre-receive")
	file, err := os.Open(path)
	if errors.Is(err, os.ErrNotExist) {
		return writeHook(repoPath, "pre-receive", PreReceiveHookScript)
	}
	if err != nil {
		return err
	}
	defer file.Close()
	data, err := io.ReadAll(io.LimitReader(file, int64(len(PreReceiveHookScript)+1)))
	if err != nil {
		return err
	}
	if string(data) == PreReceiveHookScript {
		return EnsurePreReceiveHook(repoPath)
	}
	if !strings.HasPrefix(string(data), "#!/bin/sh\n# forged pre-receive hook") {
		return errors.New("push protection requires the Forge-managed pre-receive hook")
	}
	return writeHook(repoPath, "pre-receive", PreReceiveHookScript)
}

func ensureExecutableHook(repoPath, name, script string) error {
	info, err := os.Stat(filepath.Join(repoPath, "hooks", name))
	if err == nil && info.Mode().IsRegular() && info.Mode().Perm()&0o100 != 0 {
		return nil
	}
	return writeHook(repoPath, name, script)
}

// WritePreReceiveHook installs the hook script that calls back to forged via
// FORGED_INTERNAL_URL with FORGED_INTERNAL_TOKEN to enforce repository push policy.
// These env vars are set by forged when it shells out to git-receive-pack.
func (s *Service) WritePreReceiveHook(repoPath string) error {
	return writeHook(repoPath, "pre-receive", PreReceiveHookScript)
}

func writeHook(repoPath, name, script string) error {
	hookDir := filepath.Join(repoPath, "hooks")
	if err := os.MkdirAll(hookDir, 0o755); err != nil {
		return err
	}
	hookPath := filepath.Join(hookDir, name)
	tmp, err := os.CreateTemp(hookDir, "."+name+"-*")
	if err != nil {
		return err
	}
	defer os.Remove(tmp.Name())
	defer tmp.Close()
	if _, err := tmp.WriteString(script); err != nil {
		return err
	}
	if err := errors.Join(tmp.Chmod(0o755), tmp.Close()); err != nil {
		return err
	}
	return os.Rename(tmp.Name(), hookPath)
}

// PreReceiveHookScript is the body of the installed pre-receive hook.
//
// Security: the script never assembles JSON (or any other structured payload)
// by string interpolation. Ref names are attacker-controlled — git allows
// quotes, commas, braces and arbitrary UTF-8 in them — so splicing them into a
// JSON literal let a pusher inject or override fields (e.g. a second "ref" or
// "repo_id" key, last-one-wins in encoding/json). Instead each field is
// written verbatim as a "key=value" line via printf '%s' (no format or escape
// interpretation) and streamed to forged with --data-binary @- (no curl
// @file/url-encoding semantics). forged parses and decodes the lines in Go
// (see http.parseCheckPushLines). `read -r` keeps backslashes literal, and
// mktemp avoids a predictable /tmp path.
const PreReceiveHookScript = `#!/bin/sh
# forged pre-receive hook — enforces repository push policy.
# Skips silently if the env vars aren't set (e.g. someone runs git locally).
if [ -z "$FORGED_INTERNAL_URL" ] || [ -z "$FORGED_INTERNAL_TOKEN" ] || [ -z "$FORGED_REPO_ID" ]; then
  exit 0
fi
if [ "${FORGED_SCAN_PUSH:-}" = "1" ]; then
  updates_file=$(mktemp "${TMPDIR:-/tmp}/forged-updates.XXXXXX") || exit 1
  scan_file=$(mktemp "${TMPDIR:-/tmp}/forged-scan.XXXXXX") || { rm -f "$updates_file"; exit 1; }
  trap 'rm -f "$updates_file" "$scan_file"' EXIT
  cat > "$updates_file" || exit 1
  exec < "$updates_file"
fi
status=0
storage_check=check
while read -r old new ref; do
  # NOTE: use -sS (NOT -f) so curl writes the body even on HTTP 4xx — that's
  # how the rejection reason gets back to the user. -f would silently swallow it.
  body_file=$(mktemp "${TMPDIR:-/tmp}/forged-hook.XXXXXX") || exit 1
  http=$(printf 'repo_id=%s\nold=%s\nnew=%s\nref=%s\npusher=%s\n' \
      "$FORGED_REPO_ID" "$old" "$new" "$ref" "${FORGED_PUSHER:-}" |
    curl -sS -o "$body_file" -w '%{http_code}' \
      -H "X-Forged-Internal-Token: $FORGED_INTERNAL_TOKEN" \
      -H "X-Forged-Check-Storage: $storage_check" \
      -H "X-Forged-Scan-Push: ${FORGED_SCAN_PUSH:-0}" \
      -H "Content-Type: text/plain; charset=utf-8" \
      --data-binary @- \
      "$FORGED_INTERNAL_URL/internal/check-push" 2>/dev/null)
  if [ -z "$http" ]; then
    printf 'forged: %s rejected: cannot reach forged at %s\n' "$ref" "$FORGED_INTERNAL_URL" >&2
    status=1
  elif [ "$http" != "200" ] && [ "$http" != "204" ]; then
    msg=$(tr -d '\n' < "$body_file" 2>/dev/null)
    if [ -z "$msg" ]; then msg="HTTP $http"; fi
    printf 'forged: %s rejected: %s\n' "$ref" "$msg" >&2
    status=1
  else
    case "$new" in *[!0]*) storage_check=skip ;; esac
  fi
  rm -f "$body_file"
done
if [ "$status" = "0" ] && [ "${FORGED_SCAN_PUSH:-}" = "1" ]; then
  http=$(curl -sS --max-time 18 -o "$scan_file" -w '%{http_code}' \
    -H "X-Forged-Internal-Token: $FORGED_INTERNAL_TOKEN" \
    -H "X-Forged-Repo-ID: $FORGED_REPO_ID" \
    -H "X-Forged-Pusher: ${FORGED_PUSHER:-}" \
    -H "X-Forged-Git-Quarantine: ${GIT_QUARANTINE_PATH:-}" \
    -H "Content-Type: text/plain" \
    --data-binary @"$updates_file" \
    "$FORGED_INTERNAL_URL/internal/scan-push" 2>/dev/null) || http=000
  case "$http" in
    200|204) cat "$scan_file" >&2 ;;
    *)
      if [ -s "$scan_file" ]; then
        cat "$scan_file" >&2
      else
        printf '%s\n' 'forged: secret scan unavailable' >&2
      fi
      status=1
      ;;
  esac
fi
exit $status
`

// Exists returns true if the on-disk repo exists.
func (s *Service) Exists(owner, name string) bool {
	_, err := os.Stat(s.Path(owner, name))
	return err == nil
}

// Branch describes a single branch tip.
type Branch struct {
	Name   string `json:"name"`
	Commit string `json:"commit"`
}

func (s *Service) Branches(owner, name string) ([]Branch, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return nil, mapErr(err)
	}
	iter, err := repo.Branches()
	if err != nil {
		return nil, err
	}
	var out []Branch
	err = iter.ForEach(func(ref *plumbing.Reference) error {
		out = append(out, Branch{
			Name:   ref.Name().Short(),
			Commit: ref.Hash().String(),
		})
		return nil
	})
	if err != nil {
		return nil, err
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Name < out[j].Name })
	return out, nil
}

// Commit is the lite metadata returned for list views.
type Commit struct {
	Hash      string
	Author    string
	Email     string
	Timestamp time.Time
	Subject   string
	Body      string
}

func (s *Service) Commits(owner, name, ref string, limit int) ([]Commit, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return nil, mapErr(err)
	}
	hash, err := resolveRef(repo, ref)
	if err != nil {
		return nil, err
	}
	iter, err := repo.Log(&gogit.LogOptions{From: hash})
	if err != nil {
		return nil, err
	}
	defer iter.Close()
	var out []Commit
	count := 0
	err = iter.ForEach(func(c *object.Commit) error {
		if limit > 0 && count >= limit {
			return io.EOF
		}
		count++
		subject, body := splitCommitMessage(c.Message)
		out = append(out, Commit{
			Hash:      c.Hash.String(),
			Author:    c.Author.Name,
			Email:     c.Author.Email,
			Timestamp: c.Author.When.UTC(),
			Subject:   subject,
			Body:      body,
		})
		return nil
	})
	if err != nil && !errors.Is(err, io.EOF) {
		return nil, err
	}
	return out, nil
}

// TreeEntry is one row in a directory listing.
type TreeEntry struct {
	Name string
	Type string // "blob" | "tree"
	Mode string
	Hash string
	Size int64 // 0 for tree
}

// Tree returns the listing at a given ref + subpath. subpath may be "".
func (s *Service) Tree(owner, name, ref, subpath string) ([]TreeEntry, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return nil, mapErr(err)
	}
	hash, err := resolveRef(repo, ref)
	if err != nil {
		return nil, err
	}
	commit, err := repo.CommitObject(hash)
	if err != nil {
		return nil, err
	}
	tree, err := commit.Tree()
	if err != nil {
		return nil, err
	}
	if subpath != "" && subpath != "/" {
		t, err := tree.Tree(strings.Trim(subpath, "/"))
		if err != nil {
			return nil, mapErr(err)
		}
		tree = t
	}
	var out []TreeEntry
	for _, e := range tree.Entries {
		entry := TreeEntry{
			Name: e.Name,
			Mode: e.Mode.String(),
			Hash: e.Hash.String(),
		}
		if e.Mode.IsFile() {
			entry.Type = "blob"
			if blob, err := repo.BlobObject(e.Hash); err == nil {
				entry.Size = blob.Size
			}
		} else {
			entry.Type = "tree"
		}
		out = append(out, entry)
	}
	sort.Slice(out, func(i, j int) bool {
		// trees before blobs, then alpha
		if out[i].Type != out[j].Type {
			return out[i].Type == "tree"
		}
		return out[i].Name < out[j].Name
	})
	return out, nil
}

// Blob returns the raw file content at ref + path.
func (s *Service) Blob(owner, name, ref, path string) ([]byte, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return nil, mapErr(err)
	}
	hash, err := resolveRef(repo, ref)
	if err != nil {
		return nil, err
	}
	commit, err := repo.CommitObject(hash)
	if err != nil {
		return nil, err
	}
	tree, err := commit.Tree()
	if err != nil {
		return nil, err
	}
	file, err := tree.File(strings.TrimLeft(path, "/"))
	if err != nil {
		return nil, mapErr(err)
	}
	rc, err := file.Reader()
	if err != nil {
		return nil, err
	}
	defer rc.Close()
	return io.ReadAll(rc)
}

// Snapshot returns a map of ref name (e.g. "refs/heads/main") to SHA.
// Used by push hooks to compute before/after diffs.
func (s *Service) Snapshot(owner, name string) (map[string]string, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return nil, mapErr(err)
	}
	out := map[string]string{}
	iter, err := repo.References()
	if err != nil {
		return nil, err
	}
	err = iter.ForEach(func(ref *plumbing.Reference) error {
		if ref.Type() != plumbing.HashReference {
			return nil
		}
		// Only track branches and tags (not HEAD, not internal refs).
		n := ref.Name().String()
		if !strings.HasPrefix(n, "refs/heads/") && !strings.HasPrefix(n, "refs/tags/") {
			return nil
		}
		out[n] = ref.Hash().String()
		return nil
	})
	return out, err
}

// HasAnyRef reports whether the repo has any branches/refs (i.e. non-empty).
func (s *Service) HasAnyRef(owner, name string) (bool, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return false, mapErr(err)
	}
	_, err = repo.Head()
	if err != nil {
		if errors.Is(err, plumbing.ErrReferenceNotFound) {
			return false, nil
		}
		return false, err
	}
	return true, nil
}

// resolveRef accepts: "" (HEAD), a branch short name, a tag, or a full hash.
func resolveRef(repo *gogit.Repository, ref string) (plumbing.Hash, error) {
	if ref == "" || ref == "HEAD" {
		h, err := repo.Head()
		if err != nil {
			return plumbing.ZeroHash, mapErr(err)
		}
		return h.Hash(), nil
	}
	// An explicit full SHA pins the object even if a branch or tag was given
	// that same name after a CI event was accepted.
	if plumbing.IsHash(ref) {
		return plumbing.NewHash(ref), nil
	}
	if strings.HasPrefix(ref, "refs/forks/") {
		fork, err := repo.Reference(plumbing.ReferenceName(ref), true)
		if err != nil {
			return plumbing.ZeroHash, mapErr(err)
		}
		return fork.Hash(), nil
	}
	// try as branch
	if r, err := repo.Reference(plumbing.NewBranchReferenceName(ref), true); err == nil {
		return r.Hash(), nil
	}
	// try as tag
	if r, err := repo.Reference(plumbing.NewTagReferenceName(ref), true); err == nil {
		return r.Hash(), nil
	}
	// try as raw hash
	if len(ref) >= 4 && len(ref) <= 40 {
		if h, err := repo.ResolveRevision(plumbing.Revision(ref)); err == nil {
			return *h, nil
		}
	}
	return plumbing.ZeroHash, ErrNotFound
}

// BranchCommit resolves a local branch only, without falling back to tags or
// internal fork refs.
func (s *Service) BranchCommit(owner, name, branch string) (string, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return "", mapErr(err)
	}
	ref, err := repo.Reference(plumbing.NewBranchReferenceName(branch), true)
	if err != nil {
		return "", mapErr(err)
	}
	return ref.Hash().String(), nil
}

func mapErr(err error) error {
	if err == nil {
		return nil
	}
	if errors.Is(err, gogit.ErrRepositoryNotExists) || errors.Is(err, plumbing.ErrReferenceNotFound) || errors.Is(err, object.ErrFileNotFound) || errors.Is(err, object.ErrDirectoryNotFound) {
		return ErrNotFound
	}
	return err
}

func splitCommitMessage(msg string) (subject, body string) {
	msg = strings.TrimRight(msg, "\n")
	idx := strings.Index(msg, "\n\n")
	if idx < 0 {
		return msg, ""
	}
	return msg[:idx], strings.TrimSpace(msg[idx+2:])
}
