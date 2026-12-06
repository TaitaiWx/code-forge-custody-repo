// Package ssh runs the SSH server that accepts git-receive-pack / git-upload-pack
// commands. Auth is by SSH public key; the key fingerprint maps to a user in the store.
//
// Implementation note: protocol bridging is delegated to system `git` binaries
// (git-receive-pack / git-upload-pack). The bare repos on disk are byte-compatible
// (created via go-git PlainInit). This is the same pattern Forgejo / Gitea use.
package ssh

import (
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net"
	"os/exec"
	"strconv"
	"strings"
	"sync"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"

	gssh "github.com/gliderlabs/ssh"
	xssh "golang.org/x/crypto/ssh"
)

func formatI64(n int64) string { return strconv.FormatInt(n, 10) }

type Deps struct {
	Addr     string
	HostKey  string // path; will be created if missing
	Store    *store.Store
	Auth     *auth.Service
	ReposDir string
	// OnPush, if set, is invoked after a successful git-receive-pack with
	// (before, after) ref snapshots so callers can fire webhook + CI hooks.
	OnPush func(repo *store.Repo, before, after map[string]string, pusherUsername string)
	// Env passed to git-receive-pack invocation (FORGED_INTERNAL_URL/TOKEN
	// + FORGED_REPO_ID overrides set per-call). Used by the pre-receive hook.
	InternalURL   string
	InternalToken string
	PushJournal   *gitsvc.PushJournal
}

type Server struct {
	srv           *gssh.Server
	mu            sync.Mutex // guards listener (Serve and Close run on different goroutines)
	listener      net.Listener
	store         *store.Store
	git           *gitsvc.Service
	onPush        func(repo *store.Repo, before, after map[string]string, pusherUsername string)
	internalURL   string
	internalToken string
	pushJournal   *gitsvc.PushJournal
}

func New(d Deps) (*Server, error) {
	if err := ensureHostKey(d.HostKey); err != nil {
		return nil, fmt.Errorf("host key: %w", err)
	}

	s := &Server{
		store:         d.Store,
		git:           gitsvc.New(d.ReposDir),
		onPush:        d.OnPush,
		internalURL:   d.InternalURL,
		internalToken: d.InternalToken,
		pushJournal:   d.PushJournal,
	}

	srv := &gssh.Server{
		Addr: d.Addr,
		PublicKeyHandler: func(ctx gssh.Context, key gssh.PublicKey) bool {
			fp := xssh.FingerprintSHA256(key)
			u, _, err := d.Store.FindUserByFingerprint(ctx, fp)
			if err != nil {
				return false
			}
			ctx.SetValue("user", u)
			return true
		},
		Handler: s.handle,
	}
	if err := srv.SetOption(gssh.HostKeyFile(d.HostKey)); err != nil {
		return nil, fmt.Errorf("host key option: %w", err)
	}
	s.srv = srv
	return s, nil
}

func (s *Server) ListenAndServe() error {
	ln, err := net.Listen("tcp", s.srv.Addr)
	if err != nil {
		return err
	}
	return s.Serve(ln)
}

// Serve accepts connections on an existing listener (tests bind 127.0.0.1:0).
func (s *Server) Serve(ln net.Listener) error {
	s.mu.Lock()
	s.listener = ln
	s.mu.Unlock()
	return s.srv.Serve(ln)
}

func (s *Server) Close() error {
	if s.srv != nil {
		_ = s.srv.Close()
	}
	s.mu.Lock()
	ln := s.listener
	s.mu.Unlock()
	if ln != nil {
		return ln.Close()
	}
	return nil
}

func (s *Server) handle(sess gssh.Session) {
	user, _ := sess.Context().Value("user").(*store.User)
	if user == nil {
		writeStderr(sess, "forged: authentication failed\n")
		_ = sess.Exit(1)
		return
	}

	cmd := sess.Command()
	if len(cmd) < 2 {
		writeStderr(sess, "forged: this is a git-only SSH endpoint\n")
		_ = sess.Exit(1)
		return
	}

	verb := cmd[0]
	switch verb {
	case "git-upload-pack", "git-receive-pack":
	default:
		writeStderr(sess, fmt.Sprintf("forged: unsupported command %q\n", verb))
		_ = sess.Exit(1)
		return
	}

	repoPath := strings.Trim(cmd[1], "'\"")
	owner, name, ok := parseRepoPath(repoPath)
	if !ok {
		writeStderr(sess, "forged: invalid repo path; expected /<owner>/<name>.git\n")
		_ = sess.Exit(1)
		return
	}

	repo, err := s.store.GetRepo(sess.Context(), owner, name)
	// Soft-deleted repos 404 on the web/API; they must not stay clonable or
	// pushable over SSH while sitting in the trash.
	if err != nil || s.store.IsRepoDeleted(sess.Context(), repo.ID) {
		writeStderr(sess, "forged: repo not found\n")
		_ = sess.Exit(1)
		return
	}

	requireWrite := verb == "git-receive-pack"
	if requireWrite {
		if !s.store.CanWrite(sess.Context(), repo, user.ID, user.IsAdmin) {
			writeStderr(sess, "forged: forbidden\n")
			_ = sess.Exit(1)
			return
		}
	} else {
		if !s.store.CanRead(sess.Context(), repo, user.ID, user.IsAdmin) {
			writeStderr(sess, "forged: forbidden\n")
			_ = sess.Exit(1)
			return
		}
	}

	if err := s.execGit(sess, verb, repo); err != nil {
		slog.Warn("ssh git serve error", "user", user.Username, "repo", owner+"/"+name, "verb", verb, "err", err)
		writeStderr(sess, fmt.Sprintf("forged: %s\n", err))
		_ = sess.Exit(1)
		return
	}
	_ = sess.Exit(0)
}

// execGit runs the system git-{upload,receive}-pack against the bare repo and
// pipes stdin/stdout to the SSH session.
func (s *Server) execGit(sess gssh.Session, verb string, repo *store.Repo) error {
	repoPath := s.git.Path(repo.OwnerUsername, repo.Name)
	bin, err := exec.LookPath("git")
	if err != nil {
		return fmt.Errorf("git not in PATH: %w", err)
	}

	// Snapshot refs before receive-pack so we can compute push deltas.
	var before map[string]string
	scanPush := "0"
	if verb == "git-receive-pack" {
		ctx := sess.Context()
		locationLock, err := s.git.LockRepositoryLocation(ctx, repo.ID, false)
		if err != nil {
			return fmt.Errorf("could not lock repository location: %w", err)
		}
		defer locationLock.Close()
		current, err := s.store.GetActiveRepoByID(ctx, repo.ID)
		if err != nil || current.OwnerUsername != repo.OwnerUsername || current.Name != repo.Name {
			return fmt.Errorf("repository moved or is no longer available")
		}
		repo = current
		identity, _ := ctx.Value("user").(*store.User)
		if identity == nil {
			return fmt.Errorf("authentication required")
		}
		user, err := s.store.GetActiveUserByID(ctx, identity.ID)
		if err != nil || !s.store.CanWrite(ctx, repo, user.ID, user.IsAdmin) {
			return fmt.Errorf("forbidden")
		}
		root, err := s.store.RepoApprovalRoot(sess.Context(), repo.ID)
		if err != nil {
			return fmt.Errorf("could not load organization approval scope: %w", err)
		}
		if root != 0 {
			lock, err := s.git.LockGroupApprovals(sess.Context(), root, false)
			if err != nil {
				return fmt.Errorf("could not lock organization approval policy: %w", err)
			}
			defer lock.Close()
		}
		mode, err := s.store.RepoSecretProtection(sess.Context(), repo.ID)
		if err != nil {
			return fmt.Errorf("could not load push protection: %w", err)
		}
		ensureHook := gitsvc.EnsurePreReceiveHook
		if mode != store.SecretProtectionDisabled {
			scanPush = "1"
			ensureHook = gitsvc.EnsureManagedPreReceiveHook
		} else {
			required, err := s.store.RequiresCodeownerProtection(sess.Context(), repo.ID)
			if err == nil && !required && root != 0 {
				required, err = s.store.RepoHasGroupApprovalRules(sess.Context(), repo.ID, false)
			}
			if err != nil {
				return fmt.Errorf("could not load push protection: %w", err)
			}
			if required {
				ensureHook = gitsvc.EnsureManagedPreReceiveHook
			}
		}
		if err := ensureHook(repoPath); err != nil {
			return fmt.Errorf("push policy hook unavailable: %w", err)
		}
		if s.pushJournal != nil {
			if err := gitsvc.EnsureReferenceTransactionHook(repoPath); err != nil {
				return fmt.Errorf("push journal hook unavailable: %w", err)
			}
		} else {
			before, _ = s.git.Snapshot(repo.OwnerUsername, repo.Name)
		}
	}

	cmd := exec.CommandContext(sess.Context(), bin, "-c", gitsvc.JournalRefConfig, "-c", gitsvc.ForkRefReceiveConfig, "-c", "core.hooksPath=hooks", strings.TrimPrefix(verb, "git-"), repoPath)
	cmd.Stdin = sess
	cmd.Stdout = sess
	cmd.Stderr = sess.Stderr()
	if verb == "git-receive-pack" {
		user, _ := sess.Context().Value("user").(*store.User)
		pusherName := ""
		if user != nil {
			pusherName = user.Username
		}
		cmd.Env = append(cmd.Environ(),
			"FORGED_INTERNAL_URL="+s.internalURL,
			"FORGED_INTERNAL_TOKEN="+s.internalToken,
			"FORGED_REPO_ID="+formatI64(repo.ID),
			"FORGED_PUSHER="+pusherName,
			"FORGED_SCAN_PUSH="+scanPush,
		)
		cmd.Env = append(cmd.Env, s.pushJournal.ReceiveEnvironment()...)
	}
	if repo.IsArchived && verb == "git-receive-pack" {
		writeStderr(sess, "forged: repo is archived (read-only)\n")
		return fmt.Errorf("archived")
	}
	if err := cmd.Run(); err != nil {
		var exitErr *exec.ExitError
		if errors.As(err, &exitErr) {
			return fmt.Errorf("%s exited %d", verb, exitErr.ExitCode())
		}
		if errors.Is(err, io.EOF) {
			return nil
		}
		return err
	}

	// Fire push hook on successful receive-pack.
	if verb == "git-receive-pack" && s.pushJournal == nil && s.onPush != nil {
		user, _ := sess.Context().Value("user").(*store.User)
		pusherName := ""
		if user != nil {
			pusherName = user.Username
		}
		go func() {
			after, err := s.git.Snapshot(repo.OwnerUsername, repo.Name)
			if err != nil {
				return
			}
			s.onPush(repo, before, after, pusherName)
		}()
	}
	return nil
}

func parseRepoPath(p string) (owner, name string, ok bool) {
	p = strings.TrimPrefix(p, "/")
	p = strings.TrimSuffix(p, ".git")
	// The last component identifies the repository within its namespace.
	index := strings.LastIndexByte(p, '/')
	if index < 1 || index == len(p)-1 {
		return "", "", false
	}
	for _, part := range strings.Split(p, "/") {
		if part == "" || part == "." || part == ".." || strings.Contains(part, "\\") {
			return "", "", false
		}
	}
	return p[:index], p[index+1:], true
}

func writeStderr(sess gssh.Session, msg string) {
	_, _ = io.WriteString(sess.Stderr(), msg)
}
