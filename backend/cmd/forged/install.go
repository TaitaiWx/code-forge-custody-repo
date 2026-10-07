package main

import (
	_ "embed"
	"errors"
	"flag"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"time"
)

// systemdUnit is the same template as deploy/forged.service. We embed it so
// `forged install` works on a fresh box without checking out the repo.
//
//go:embed install_unit.service
var systemdUnit string

// runInstall lays down a systemd-managed forged install on a Linux host:
//  1. creates the `forged` system user + data dir
//  2. copies the running binary to /usr/local/bin/forged
//  3. writes /etc/systemd/system/forged.service
//  4. enables (but does NOT start) the service
//
// Idempotent: re-running is safe (skips already-done steps with a note).
// Requires root. Linux only.
func runInstall(args []string) error {
	fs := flag.NewFlagSet("install", flag.ExitOnError)
	dataDir := fs.String("data-dir", "/var/lib/forged", "where to store the database, repos, and backups")
	user := fs.String("user", "forged", "system user that owns the data dir + runs the service")
	binaryDest := fs.String("binary", "/usr/local/bin/forged", "where to copy the forged binary")
	yes := fs.Bool("yes", false, "skip confirmation prompt")
	_ = fs.Parse(args)
	// main() strips --data-dir before the FlagSet sees it; recover it here.
	if dd := peekDataDir(); dd != "" {
		*dataDir = dd
	}

	if runtime.GOOS != "linux" {
		return fmt.Errorf("forged install is Linux-only (you're on %s); use docker compose or run `forged serve` directly", runtime.GOOS)
	}
	if os.Geteuid() != 0 {
		return errors.New("must run as root (try: sudo forged install)")
	}

	self, err := os.Executable()
	if err != nil {
		return fmt.Errorf("locate self: %w", err)
	}
	if real, err := filepath.EvalSymlinks(self); err == nil {
		self = real
	}

	fmt.Println("=== forged install ===")
	fmt.Printf("  binary  : %s → %s\n", self, *binaryDest)
	fmt.Printf("  user    : %s\n", *user)
	fmt.Printf("  data dir: %s\n", *dataDir)
	fmt.Printf("  service : /etc/systemd/system/forged.service\n")
	if !*yes {
		fmt.Print("\nProceed? [y/N] ")
		var ans string
		_, _ = fmt.Scanln(&ans)
		if ans != "y" && ans != "Y" {
			return errors.New("aborted")
		}
	}

	if _, err := exec.LookPath("useradd"); err != nil {
		return errors.New("useradd not found — needs a Linux distro with shadow-utils")
	}
	if err := exec.Command("id", *user).Run(); err != nil {
		fmt.Printf("[+] creating system user %s\n", *user)
		if out, err := exec.Command("useradd", "--system", "--no-create-home",
			"--home-dir", *dataDir, "--shell", "/usr/sbin/nologin", *user).CombinedOutput(); err != nil {
			return fmt.Errorf("useradd: %w (%s)", err, string(out))
		}
	} else {
		fmt.Printf("[=] user %s already exists\n", *user)
	}

	if err := os.MkdirAll(*dataDir, 0o755); err != nil {
		return fmt.Errorf("mkdir %s: %w", *dataDir, err)
	}
	if out, err := exec.Command("chown", "-R", *user+":"+*user, *dataDir).CombinedOutput(); err != nil {
		return fmt.Errorf("chown: %w (%s)", err, string(out))
	}
	fmt.Printf("[+] data dir %s ready\n", *dataDir)

	if err := installFile(self, *binaryDest, 0o755); err != nil {
		return fmt.Errorf("install binary: %w", err)
	}
	fmt.Printf("[+] binary installed at %s\n", *binaryDest)

	unit := systemdUnit
	if *dataDir != "/var/lib/forged" {
		unit = strings.ReplaceAll(unit, "/var/lib/forged", *dataDir)
	}
	if *binaryDest != "/usr/local/bin/forged" {
		unit = strings.ReplaceAll(unit, "/usr/local/bin/forged", *binaryDest)
	}
	if *user != "forged" {
		unit = strings.ReplaceAll(unit, "User=forged", "User="+*user)
		unit = strings.ReplaceAll(unit, "Group=forged", "Group="+*user)
	}
	if err := os.WriteFile("/etc/systemd/system/forged.service", []byte(unit), 0o644); err != nil {
		return fmt.Errorf("write unit: %w", err)
	}
	fmt.Println("[+] /etc/systemd/system/forged.service written")

	if out, err := exec.Command("systemctl", "daemon-reload").CombinedOutput(); err != nil {
		return fmt.Errorf("daemon-reload: %w (%s)", err, string(out))
	}
	if out, err := exec.Command("systemctl", "enable", "forged.service").CombinedOutput(); err != nil {
		return fmt.Errorf("enable: %w (%s)", err, string(out))
	}
	fmt.Println("[+] service enabled at boot")

	// Don't auto-start: admin still needs to finish setup in the browser.
	fmt.Println("\n=== Done ===")
	fmt.Println("Next steps:")
	fmt.Println("  1. sudo systemctl start forged          # start the service")
	fmt.Println("  2. open http://<this-host>:8080         # finish setup in the browser")
	fmt.Println("  3. (optional) put nginx/caddy in front  # see docs/DEPLOY.md")
	fmt.Println("\nLogs: sudo journalctl -u forged -f")
	return nil
}

// runSelfTest spins up the binary against a temp data dir, hits /api/health,
// and exits 0 on success / non-zero on failure.
func runSelfTest(args []string) error {
	fs := flag.NewFlagSet("self-test", flag.ExitOnError)
	_ = fs.Parse(args)

	tmp, err := os.MkdirTemp("", "forged-selftest-*")
	if err != nil {
		return err
	}
	defer os.RemoveAll(tmp)

	self, err := os.Executable()
	if err != nil {
		return err
	}
	port, err := pickFreePort()
	if err != nil {
		return err
	}
	sshPort, _ := pickFreePort()
	addr := fmt.Sprintf("127.0.0.1:%d", port)

	cmd := exec.Command(self, "serve",
		"--data-dir", tmp,
		"--http", addr,
		"--ssh", fmt.Sprintf("127.0.0.1:%d", sshPort))
	cmd.Env = append(os.Environ(), "FORGED_BACKUP_SCHEDULE_HOURS=0")
	cmd.Stdout = os.Stderr
	cmd.Stderr = os.Stderr
	if err := cmd.Start(); err != nil {
		return fmt.Errorf("start: %w", err)
	}
	defer func() {
		_ = cmd.Process.Kill()
		_, _ = cmd.Process.Wait()
	}()

	url := "http://" + addr + "/api/health"
	if err := waitForHealthy(url, 5*time.Second); err != nil {
		return fmt.Errorf("server didn't become healthy at %s within 5s: %w", url, err)
	}
	fmt.Printf("✓ forged self-test OK — binary works, db migrates, ports free\n")
	fmt.Printf("  tested at %s\n", url)
	return nil
}

// --- helpers ---

func installFile(src, dst string, mode os.FileMode) error {
	in, err := os.Open(src)
	if err != nil {
		return err
	}
	defer in.Close()
	if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
		return err
	}
	tmp := dst + ".tmp"
	out, err := os.OpenFile(tmp, os.O_WRONLY|os.O_CREATE|os.O_TRUNC, mode)
	if err != nil {
		return err
	}
	if _, err := io.Copy(out, in); err != nil {
		out.Close()
		os.Remove(tmp)
		return err
	}
	if err := out.Close(); err != nil {
		return err
	}
	return os.Rename(tmp, dst)
}

func pickFreePort() (int, error) {
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return 0, err
	}
	defer l.Close()
	return l.Addr().(*net.TCPAddr).Port, nil
}

func waitForHealthy(url string, timeout time.Duration) error {
	c := &http.Client{Timeout: 1 * time.Second}
	deadline := time.Now().Add(timeout)
	var lastErr error
	for time.Now().Before(deadline) {
		resp, err := c.Get(url)
		if err == nil {
			resp.Body.Close()
			if resp.StatusCode == 200 {
				return nil
			}
			lastErr = fmt.Errorf("HTTP %d", resp.StatusCode)
		} else {
			lastErr = err
		}
		time.Sleep(200 * time.Millisecond)
	}
	if lastErr == nil {
		lastErr = errors.New("timeout")
	}
	return lastErr
}
