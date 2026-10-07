package main

import (
	"errors"
	"flag"
	"fmt"
	"net/url"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"

	"golang.org/x/crypto/ssh"

	"github.com/fengwenxuan/forged/internal/config"
)

// =============================================================================
// `forged replicate` — Litestream wrapper.
//
// Auto-generates a litestream config from forged's data dir + the supplied
// replica URL, then exec's `litestream replicate -config <tmp>.yml`.
// Litestream binary must be on PATH (apt install litestream / brew install ...).
//
// Targets Litestream >= 0.5 (LTX format): exactly one replica per database,
// snapshot policy lives in the top-level `snapshot:` block. Verified
// end-to-end (replicate → restore → forged serves restored db) against
// file://, S3 (MinIO or gofakes3) and SFTP by scripts/litestream-ha-test.sh.
// =============================================================================

// replicateOpts carries settings that can't be expressed in the replica URL.
type replicateOpts struct {
	SFTPKeyPath string // private key file for SFTP auth
	SFTPHostKey string // pinned SFTP host key, authorized_keys format
	MetricsAddr string // litestream Prometheus listener, e.g. ":9090"
}

func runReplicate(args []string) error {
	fs := flag.NewFlagSet("replicate", flag.ExitOnError)
	dataDir := fs.String("data-dir", "", "forged data dir (default $FORGED_DATA_DIR or .)")
	configOnly := fs.Bool("config-only", false, "print generated litestream config + exit")
	sftpKey := fs.String("sftp-key", "", "SFTP: private key file used to authenticate")
	sftpHostKeyFile := fs.String("sftp-host-key-file", "", "SFTP: server host key to pin (authorized_keys or ssh-keyscan format)")
	metricsAddr := fs.String("metrics-addr", "", "expose litestream Prometheus metrics on this addr (e.g. :9090)")
	_ = fs.Parse(args)

	if fs.NArg() < 1 {
		return fmt.Errorf("usage: forged replicate [--data-dir=...] [--config-only] [--metrics-addr=:9090] <replica-url>\n" +
			"  examples:\n" +
			"    forged replicate s3://my-bucket/forged\n" +
			"    forged replicate 's3://my-bucket/forged?endpoint=https://minio.lan:9000&region=us-east-1&forcePathStyle=true'\n" +
			"    forged replicate --sftp-key=/etc/forged/backup_ed25519 --sftp-host-key-file=/etc/forged/nas.pub \\\n" +
			"        sftp://backup@nas:22/srv/backup/forged\n" +
			"    forged replicate file:///mnt/backup/forged\n" +
			"  S3 credentials are read from AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY (or LITESTREAM_*) in the environment.")
	}
	target := fs.Arg(0)

	opts := replicateOpts{MetricsAddr: *metricsAddr}
	if *sftpKey != "" {
		abs, err := filepath.Abs(*sftpKey)
		if err != nil {
			return err
		}
		opts.SFTPKeyPath = abs
	}
	if *sftpHostKeyFile != "" {
		hk, err := readSSHHostKey(*sftpHostKeyFile)
		if err != nil {
			return err
		}
		opts.SFTPHostKey = hk
	}

	// main() strips --data-dir from args for every command except init/serve,
	// so the flag above is normally empty — fall back to the raw os.Args value.
	// (Before this, `forged replicate --data-dir=X` silently used the cwd.)
	dd := *dataDir
	if dd == "" {
		dd = peekDataDir()
	}
	if dd == "" {
		dd = config.FromEnv().DataDir
	}
	if dd == "" || dd == "." {
		// Prefer current working dir.
		dd, _ = os.Getwd()
	}
	// Litestream resolves relative db paths against its own cwd; pin it.
	dbPath, err := filepath.Abs(filepath.Join(dd, "forged.db"))
	if err != nil {
		return err
	}
	if _, err := os.Stat(dbPath); err != nil {
		return fmt.Errorf("forged.db not found at %s: %w", dbPath, err)
	}

	yaml, err := buildLitestreamConfig(dbPath, target, opts)
	if err != nil {
		return err
	}
	if *configOnly {
		fmt.Print(yaml)
		return nil
	}
	if _, err := exec.LookPath("litestream"); err != nil {
		return fmt.Errorf("litestream binary not found in PATH.\nInstall:\n  apt install litestream  # debian/ubuntu\n  brew install benbjohnson/litestream/litestream  # macos\n  https://litestream.io/install/")
	}
	tmp, err := os.CreateTemp("", "forged-litestream-*.yml")
	if err != nil {
		return err
	}
	defer os.Remove(tmp.Name())
	if _, err := tmp.WriteString(yaml); err != nil {
		tmp.Close()
		return err
	}
	tmp.Close()
	fmt.Printf("==> replicating %s → %s\n", dbPath, redactURL(target))
	fmt.Printf("    litestream config: %s\n\n", tmp.Name())
	c := exec.Command("litestream", "replicate", "-config", tmp.Name())
	c.Stdout = os.Stdout
	c.Stderr = os.Stderr
	// Forward SIGINT/SIGTERM to litestream so `systemctl stop` / `docker stop`
	// lets it do its final shutdown sync. Without this, forged died on the
	// default handler and left litestream running as an orphan (and the temp
	// config behind).
	sigs := make(chan os.Signal, 1)
	signal.Notify(sigs, syscall.SIGINT, syscall.SIGTERM)
	defer signal.Stop(sigs)
	if err := c.Start(); err != nil {
		return err
	}
	go func() {
		for s := range sigs {
			_ = c.Process.Signal(s)
		}
	}()
	err = c.Wait()
	var exitErr *exec.ExitError
	if errors.As(err, &exitErr) && !exitErr.Exited() {
		// Terminated by the signal we forwarded: a clean stop.
		return nil
	}
	return err
}

// readSSHHostKey accepts either an authorized_keys line ("ssh-ed25519 AAAA…")
// or `ssh-keyscan` / known_hosts output ("host ssh-ed25519 AAAA…") and returns
// the key in authorized_keys format, which is what litestream's `host-key`
// field expects.
func readSSHHostKey(path string) (string, error) {
	buf, err := os.ReadFile(path)
	if err != nil {
		return "", fmt.Errorf("read sftp host key: %w", err)
	}
	if pub, _, _, _, err := ssh.ParseAuthorizedKey(buf); err == nil {
		return strings.TrimSpace(string(ssh.MarshalAuthorizedKey(pub))), nil
	}
	rest := buf
	for len(rest) > 0 {
		_, _, pub, _, next, err := ssh.ParseKnownHosts(rest)
		if err != nil {
			break
		}
		if pub != nil {
			return strings.TrimSpace(string(ssh.MarshalAuthorizedKey(pub))), nil
		}
		rest = next
	}
	return "", fmt.Errorf("no SSH public key found in %s (expected authorized_keys or ssh-keyscan format)", path)
}

// redactURL hides a password embedded in a replica URL before it's printed.
func redactURL(raw string) string {
	u, err := url.Parse(raw)
	if err != nil {
		return raw
	}
	return u.Redacted()
}

// yq quotes a scalar for YAML. Go's %q output is a valid YAML double-quoted
// string, so paths/keys containing spaces, ':' or '#' survive intact.
func yq(s string) string { return strconv.Quote(s) }

// buildLitestreamConfig renders a Litestream >= 0.5 config for one database
// and one replica. Supported targets:
//
//	s3://bucket/path[?endpoint=URL&region=R&forcePathStyle=true&skipVerify=true]
//	sftp://user[:password]@host[:port]/abs/path   (+ opts.SFTPKeyPath / SFTPHostKey)
//	file:///abs/path
//	anything else is passed through as `url:` (gs://, abs://, webdav://…)
func buildLitestreamConfig(dbPath, target string, opts replicateOpts) (string, error) {
	var r strings.Builder // replica block, indented under `replica:`
	field := func(k, v string) { r.WriteString(fmt.Sprintf("      %s: %s\n", k, v)) }

	switch {
	case strings.HasPrefix(target, "s3://"):
		u, err := url.Parse(target)
		if err != nil {
			return "", fmt.Errorf("parse s3 url: %w", err)
		}
		if u.Host == "" {
			return "", fmt.Errorf("s3 url needs a bucket: s3://<bucket>/<path>")
		}
		q := u.Query()
		field("type", "s3")
		field("bucket", yq(u.Host))
		if p := strings.Trim(u.Path, "/"); p != "" {
			field("path", yq(p))
		}
		if v := q.Get("region"); v != "" {
			field("region", yq(v))
		}
		if v := q.Get("endpoint"); v != "" {
			field("endpoint", yq(v))
		}
		if v := q.Get("forcePathStyle"); v != "" {
			field("force-path-style", strconv.FormatBool(v == "true"))
		}
		if q.Get("skipVerify") == "true" {
			field("skip-verify", "true")
		}
		r.WriteString("      # Credentials: AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY (or LITESTREAM_*) env, or IAM role.\n")
	case strings.HasPrefix(target, "sftp://"):
		u, err := url.Parse(target)
		if err != nil {
			return "", fmt.Errorf("parse sftp url: %w", err)
		}
		// Tolerate the scp-style "host:/path" spelling: url.Parse leaves a
		// dangling ':' on the host, which litestream would dial as port "".
		host := strings.TrimSuffix(u.Host, ":")
		if host == "" {
			return "", fmt.Errorf("sftp url needs a host: sftp://user@host[:port]/path")
		}
		if u.User == nil || u.User.Username() == "" {
			return "", fmt.Errorf("sftp url needs a user: sftp://user@%s%s", host, u.Path)
		}
		if u.Path == "" || u.Path == "/" {
			return "", fmt.Errorf("sftp url needs a directory path: sftp://user@%s/<path>", host)
		}
		password, hasPassword := u.User.Password()
		if !hasPassword && opts.SFTPKeyPath == "" {
			// litestream has no ssh-agent support; without either it can't log in.
			return "", fmt.Errorf("sftp needs credentials: pass --sftp-key=<private key file> or put a password in the URL")
		}
		field("type", "sftp")
		field("host", yq(host))
		field("user", yq(u.User.Username()))
		field("path", yq(u.Path))
		if hasPassword {
			field("password", yq(password))
		}
		if opts.SFTPKeyPath != "" {
			field("key-path", yq(opts.SFTPKeyPath))
		}
		if opts.SFTPHostKey != "" {
			field("host-key", yq(opts.SFTPHostKey))
		} else {
			r.WriteString("      # WARNING: host key not pinned (litestream logs a warning). Use --sftp-host-key-file.\n")
		}
	case strings.HasPrefix(target, "file://"):
		field("type", "file")
		field("path", yq(strings.TrimPrefix(target, "file://")))
	default:
		field("url", yq(target))
	}

	var b strings.Builder
	b.WriteString("# Generated by `forged replicate` — see docs/DEPLOY.md\n")
	b.WriteString("# Requires Litestream >= 0.5. Restore with:\n")
	b.WriteString(fmt.Sprintf("#   litestream restore -config <this file> -o <new.db> %s\n", dbPath))
	if opts.MetricsAddr != "" {
		b.WriteString(fmt.Sprintf("addr: %s\n", yq(opts.MetricsAddr)))
	}
	b.WriteString("snapshot:\n")
	b.WriteString("  interval: 24h\n")
	b.WriteString("  retention: 720h  # 30 days\n")
	b.WriteString("dbs:\n")
	b.WriteString(fmt.Sprintf("  - path: %s\n", yq(dbPath)))
	b.WriteString("    replica:\n")
	b.WriteString(r.String())
	return b.String(), nil
}
