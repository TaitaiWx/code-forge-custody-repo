package main

import (
	"context"
	"flag"
	"fmt"
	"net"
	"os"
	"os/exec"
	"strings"

	"github.com/fengwenxuan/forged/internal/config"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
)

// runDoctor performs a series of read-only sanity checks. It does NOT mutate
// state. Useful before starting `forged serve` for the first time, or after
// migrating data between machines.
func runDoctor(args []string) error {
	fs := flag.NewFlagSet("doctor", flag.ExitOnError)
	dataDir := fs.String("data-dir", "", "data directory (default . or $FORGED_DATA_DIR)")
	_ = fs.Parse(args)

	cfg := config.FromEnv()
	if dd := resolveDataDir(*dataDir); dd != "" {
		cfg.DataDir = dd
	}

	pass, fail, warn := 0, 0, 0
	report := func(status, msg string, detail ...string) {
		switch status {
		case "ok":
			fmt.Printf("  ✓ %s\n", msg)
			pass++
		case "fail":
			fmt.Printf("  ✗ %s\n", msg)
			fail++
		case "warn":
			fmt.Printf("  ! %s\n", msg)
			warn++
		}
		for _, d := range detail {
			fmt.Printf("      %s\n", d)
		}
	}

	fmt.Println("forged doctor — checking install...")
	fmt.Printf("data_dir: %s\n", cfg.DataDir)
	fmt.Printf("http_addr: %s    ssh_addr: %s\n\n", cfg.HTTPAddr, cfg.SSHAddr)

	// 1. Data dir + subdirs writable.
	for _, d := range []struct{ path, name string }{
		{cfg.DataDir, "data dir"},
		{cfg.ReposDir(), "repos dir"},
		{cfg.CIWorkDir(), "ci work dir"},
		{cfg.ArtifactsDir(), "artifacts dir"},
		{cfg.ReleaseAssetsDir(), "release assets dir"},
		{cfg.BackupsDir(), "backups dir"},
	} {
		if err := checkWritable(d.path); err != nil {
			report("fail", d.name+" not writable", err.Error())
		} else {
			report("ok", d.name+" writable: "+d.path)
		}
	}

	// 2. DB opens + migrations apply (idempotent).
	if _, err := os.Stat(cfg.DBPath()); err != nil && !cfg.UsesPostgres() {
		report("warn", "no database yet (run `forged init` or visit the web setup wizard)")
	} else {
		st, err := openConfiguredStore(cfg)
		if err != nil {
			report("fail", "open db", err.Error())
		} else {
			if err := st.Migrate(context.Background()); err != nil {
				report("fail", "migrate db", err.Error())
			} else {
				n, _ := st.CountUsers(context.Background())
				report("ok", fmt.Sprintf("db ok (%d user(s))", n))
			}
			st.Close()
		}
	}

	// 3. Internal token + host key presence.
	if _, err := os.Stat(cfg.InternalTokenPath()); err != nil {
		report("warn", "internal token missing — will be generated on first `serve`")
	} else {
		report("ok", "internal token present")
	}
	if _, err := os.Stat(cfg.HostKeyPath()); err != nil {
		report("warn", "ssh host key missing — will be generated on first `serve`")
	} else {
		report("ok", "ssh host key present (preserve this when migrating!)")
	}

	// 4. External binaries.
	if err := gitsvc.CheckReceiveGit(); err == nil {
		report("ok", "git supports reference transactions")
	} else {
		report("fail", err.Error())
	}
	if p, err := exec.LookPath("curl"); err == nil {
		report("ok", "curl binary: "+p)
	} else {
		report("fail", "curl binary not in $PATH (required by the Git push hook)")
	}
	if p, err := exec.LookPath("docker"); err == nil {
		report("ok", "docker binary: "+p+" (CI will use containers)")
	} else {
		report("warn", "docker not in $PATH (CI will fall back to plain os/exec)")
	}

	// 5. Port availability — only meaningful when serve isn't already running.
	if err := portFree(cfg.HTTPAddr); err != nil {
		report("warn", "HTTP port "+cfg.HTTPAddr+" appears to be in use (forged may already be running)", err.Error())
	} else {
		report("ok", "HTTP port "+cfg.HTTPAddr+" available")
	}
	if err := portFree(cfg.SSHAddr); err != nil {
		report("warn", "SSH port "+cfg.SSHAddr+" appears to be in use", err.Error())
	} else {
		report("ok", "SSH port "+cfg.SSHAddr+" available")
	}

	// 6. SMTP / AI configuration presence (just env presence — actual reachability
	// requires admin click in the web UI).
	if cfg.SMTPHost != "" {
		report("ok", "SMTP configured: "+cfg.SMTPHost+":"+itoa(cfg.SMTPPort))
	} else {
		report("warn", "SMTP not configured (password reset emails won't be sent)")
	}
	if cfg.AIAPIKey != "" {
		report("ok", "AI provider configured: "+cfg.AIBaseURL+" model="+cfg.AIModel)
	} else {
		report("warn", "AI not configured (FORGED_AI_API_KEY) — AI features disabled")
	}

	fmt.Printf("\nresult: %d pass, %d warn, %d fail\n", pass, warn, fail)
	if fail > 0 {
		os.Exit(2)
	}
	return nil
}

func checkWritable(path string) error {
	if err := os.MkdirAll(path, 0o755); err != nil {
		return err
	}
	probe := path + "/.doctor-probe"
	if err := os.WriteFile(probe, []byte("x"), 0o644); err != nil {
		return err
	}
	return os.Remove(probe)
}

func portFree(addr string) error {
	if !strings.Contains(addr, ":") {
		addr = "127.0.0.1" + addr
	}
	if strings.HasPrefix(addr, ":") {
		addr = "127.0.0.1" + addr
	}
	l, err := net.Listen("tcp", addr)
	if err != nil {
		return err
	}
	_ = l.Close()
	return nil
}

func itoa(n int) string { return fmt.Sprintf("%d", n) }
