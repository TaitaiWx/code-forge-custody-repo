package mirror

import (
	"bytes"
	"context"
	"errors"
	"io"
	"maps"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"sort"
	"strings"
	"syscall"
	"time"

	"github.com/go-git/go-git/v5/plumbing"
)

const mirrorBatchSize = 32

var errAtomicUnsupported = errors.New("the destination does not support atomic Git pushes")

type refChange struct{ name, before, after string }

type transport struct {
	url, dir, objects, username, credential string
}

func newTransport(url, repoPath, username, credential string) (*transport, func(), error) {
	objects, err := filepath.Abs(filepath.Join(repoPath, "objects"))
	if err != nil {
		return nil, nil, err
	}
	dir, err := os.MkdirTemp("", "forged-push-mirror-")
	if err != nil {
		return nil, nil, errors.New("could not prepare temporary Git storage")
	}
	g := &transport{url: url, dir: dir, objects: objects, username: username, credential: credential}
	return g, func() { _ = os.RemoveAll(dir) }, nil
}

func (g *transport) command(ctx context.Context, args ...string) *exec.Cmd {
	args = append([]string{"-C", g.dir, "-c", "http.followRedirects=false", "-c", "http.sslVerify=true",
		"-c", "http.proxy=", "-c", "credential.helper=", "-c", "core.hooksPath=" + os.DevNull, "-c", "push.gpgSign=false"}, args...)
	cmd := exec.CommandContext(ctx, "git", args...)
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	cmd.Cancel = func() error { return syscall.Kill(-cmd.Process.Pid, syscall.SIGKILL) }
	cmd.WaitDelay = 2 * time.Second
	cmd.Env = []string{"PATH=" + os.Getenv("PATH"), "HOME=" + g.dir, "LANG=C", "GIT_CONFIG_GLOBAL=" + os.DevNull,
		"GIT_CONFIG_NOSYSTEM=1", "GIT_TERMINAL_PROMPT=0", "GIT_ALLOW_PROTOCOL=http:https"}
	if g.credential != "" {
		cmd.Env = append(cmd.Env, "GIT_ASKPASS="+filepath.Join(g.dir, "askpass"),
			"FORGED_MIRROR_USERNAME="+g.username, "FORGED_MIRROR_CREDENTIAL="+g.credential)
	}
	return cmd
}

func (g *transport) prepare(ctx context.Context) error {
	if err := g.command(ctx, "init", "--bare", "--template=", "--quiet").Run(); err != nil {
		return errors.New("could not initialize temporary Git storage")
	}
	if strings.ContainsAny(g.objects, "\r\n") {
		return errors.New("invalid local repository object directory")
	}
	if err := os.WriteFile(filepath.Join(g.dir, "objects", "info", "alternates"), []byte(g.objects+"\n"), 0o600); err != nil {
		return errors.New("could not mount local repository objects in the mirror")
	}
	if g.credential != "" {
		const askpass = `#!/bin/sh
case "$1" in
  Username*) printf '%s\n' "$FORGED_MIRROR_USERNAME" ;;
  Password*) printf '%s\n' "$FORGED_MIRROR_CREDENTIAL" ;;
  *) exit 1 ;;
esac
`
		if err := os.WriteFile(filepath.Join(g.dir, "askpass"), []byte(askpass), 0o700); err != nil {
			return errors.New("could not start the destination credential helper")
		}
	}
	return nil
}

type limitedOutput struct {
	bytes.Buffer
	limit int
}

func (b *limitedOutput) Write(p []byte) (int, error) {
	if left := b.limit - b.Len(); len(p) > left {
		_, _ = b.Buffer.Write(p[:left])
		return len(p), nil
	}
	return b.Buffer.Write(p)
}

func (g *transport) remoteCommand(ctx context.Context, output io.Writer, args ...string) error {
	cmd := g.command(ctx, args...)
	cmd.Stdout = output
	stderr := &limitedOutput{limit: 64 << 10}
	cmd.Stderr = stderr
	if err := cmd.Run(); err != nil {
		if ctx.Err() != nil {
			return ctx.Err()
		}
		// Remote diagnostics are untrusted and can echo credentials or data.
		reason := strings.ToLower(stderr.String())
		switch {
		case strings.Contains(reason, "authentication failed"), strings.Contains(reason, "returned error: 401"), strings.Contains(reason, "returned error: 403"), strings.Contains(reason, "could not read username"):
			return errors.New("the destination rejected the mirror credentials or write permission")
		case strings.Contains(reason, "certificate"), strings.Contains(reason, "ssl"):
			return errors.New("the destination TLS connection failed verification")
		case strings.Contains(reason, "does not support --atomic"):
			return errAtomicUnsupported
		case strings.Contains(reason, "stale info"):
			return errors.New("a destination ref changed during the mirror attempt")
		}
		return errors.New("the destination Git request failed")
	}
	return nil
}

func (g *transport) remoteRefs(ctx context.Context) (map[string]string, error) {
	const maxRefsOutput = 16 << 20
	out := &limitedOutput{limit: maxRefsOutput}
	if err := g.remoteCommand(ctx, out, "ls-remote", "--refs", "--heads", "--tags", "--", g.url); err != nil {
		return nil, err
	}
	if out.Len() == maxRefsOutput {
		return nil, errors.New("the destination advertised too many refs to process safely")
	}
	refs := make(map[string]string)
	for line := range strings.SplitSeq(strings.TrimSpace(out.String()), "\n") {
		if line == "" {
			continue
		}
		sha, ref, ok := strings.Cut(line, "\t")
		if !ok || !plumbing.IsHash(sha) || !mirrorRef(ref) {
			return nil, errors.New("the destination returned an invalid branch or tag reference")
		}
		refs[ref] = sha
	}
	return refs, nil
}

func mirrorRef(ref string) bool {
	return (strings.HasPrefix(ref, "refs/heads/") || strings.HasPrefix(ref, "refs/tags/")) && plumbing.ReferenceName(ref).Validate() == nil
}

func (g *transport) push(ctx context.Context, changes []refChange, atomic bool) error {
	args := []string{"push", "--porcelain", "--no-verify", "--no-follow-tags", "--recurse-submodules=no"}
	if atomic {
		args = append(args, "--atomic")
	}
	for _, change := range changes {
		args = append(args, "--force-with-lease="+change.name+":"+change.before)
	}
	args = append(args, "--", g.url)
	for _, change := range changes {
		args = append(args, change.after+":"+change.name)
	}
	return g.remoteCommand(ctx, io.Discard, args...)
}

func (g *transport) sync(ctx context.Context, local, previous map[string]string, prune, overwrite bool, save func(map[string]string) error) (int, error) {
	if err := g.prepare(ctx); err != nil {
		return 0, err
	}
	remote, err := g.remoteRefs(ctx)
	if err != nil {
		return 0, err
	}
	tracked := make(map[string]string, len(previous))
	for ref, oid := range previous {
		if mirrorRef(ref) && plumbing.IsHash(oid) {
			tracked[ref] = oid
		}
	}
	var prunes, updates []refChange
	conflicts := 0
	for _, ref := range slices.Sorted(maps.Keys(tracked)) {
		if _, exists := local[ref]; exists {
			continue
		}
		if remote[ref] == "" {
			delete(tracked, ref)
		} else if prune {
			if remote[ref] != tracked[ref] {
				conflicts++
				continue
			}
			prunes = append(prunes, refChange{name: ref, before: tracked[ref]})
			delete(remote, ref)
		}
	}
	remoteNames := slices.Sorted(maps.Keys(remote))
	for _, ref := range slices.Sorted(maps.Keys(local)) {
		want, current := local[ref], remote[ref]
		if !mirrorRef(ref) || !plumbing.IsHash(want) {
			return conflicts, errors.New("the source contains an invalid branch or tag reference")
		}
		if current == want {
			tracked[ref] = want
			continue
		}
		if current == "" && refPathConflict(ref, remote, remoteNames) {
			conflicts++
			continue
		}
		if current != "" && !overwrite {
			fastForward := strings.HasPrefix(ref, "refs/heads/") &&
				g.command(ctx, "merge-base", "--is-ancestor", current, want).Run() == nil
			if ctx.Err() != nil {
				return conflicts, ctx.Err()
			}
			if !fastForward {
				conflicts++
				continue
			}
		}
		updates = append(updates, refChange{ref, current, want})
	}
	if !maps.Equal(previous, tracked) {
		if err := save(tracked); err != nil {
			return conflicts, err
		}
	}
	publish := func(batch []refChange, atomic bool) error {
		if err := g.push(ctx, batch, atomic); err != nil {
			return err
		}
		for _, change := range batch {
			if change.after == "" {
				delete(tracked, change.name)
			} else {
				tracked[change.name] = change.after
			}
		}
		return save(tracked)
	}
	atomic := true
	// Delete before creating refs whose names overlap, such as topic and topic/fix.
	for _, changes := range [][]refChange{prunes, updates} {
		for batch := range slices.Chunk(changes, mirrorBatchSize) {
			if atomic || len(batch) == 1 {
				err := publish(batch, len(batch) > 1)
				if err == nil {
					continue
				}
				if !errors.Is(err, errAtomicUnsupported) {
					return conflicts, err
				}
				atomic = false
			}
			for i := range batch {
				if err := publish(batch[i:i+1], false); err != nil {
					return conflicts, err
				}
			}
		}
	}
	return conflicts, nil
}

func refPathConflict(ref string, remote map[string]string, names []string) bool {
	for parent := ref; ; {
		end := strings.LastIndexByte(parent, '/')
		if end < 0 {
			break
		}
		parent = parent[:end]
		if _, exists := remote[parent]; exists {
			return true
		}
	}
	prefix := ref + "/"
	index := sort.SearchStrings(names, prefix)
	return index < len(names) && strings.HasPrefix(names[index], prefix)
}
