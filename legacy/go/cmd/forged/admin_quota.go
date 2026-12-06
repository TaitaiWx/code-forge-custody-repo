package main

import (
	"context"
	"flag"
	"fmt"
	"os"
	"strconv"
	"strings"
	"text/tabwriter"
	"time"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
)

// =============================================================================
// `forged user disable <name>` — soft-deletes a user (and cascades to repos).
// =============================================================================

func runUserDisable(args []string) error {
	if len(args) < 1 {
		return fmt.Errorf("usage: forged user disable <username>")
	}
	st, cfg, err := openStore()
	if err != nil {
		return err
	}
	defer st.Close()
	u, err := st.GetUserByUsername(context.Background(), args[0])
	if err != nil {
		return fmt.Errorf("user not found: %s", args[0])
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	mirrors, err := gitsvc.New(cfg.ReposDir()).LockPersonalMirrors(ctx, u.ID, true)
	if err != nil {
		return fmt.Errorf("lock personal repository mirrors: %w", err)
	}
	defer mirrors.Close()
	if err := st.SoftDeleteUser(context.Background(), u.ID); err != nil {
		return err
	}
	fmt.Printf("user %q disabled (and %d repo(s) sent to trash)\n", args[0], 0)
	return nil
}

// =============================================================================
// `forged user enable <name>` — restores from trash.
// =============================================================================

func runUserEnable(args []string) error {
	if len(args) < 1 {
		return fmt.Errorf("usage: forged user enable <username>")
	}
	st, _, err := openStore()
	if err != nil {
		return err
	}
	defer st.Close()
	u, err := st.GetUserByUsername(context.Background(), args[0])
	if err != nil {
		return fmt.Errorf("user not found: %s", args[0])
	}
	if err := st.RestoreUser(context.Background(), u.ID); err != nil {
		return err
	}
	fmt.Printf("user %q re-enabled\n", args[0])
	return nil
}

// =============================================================================
// `forged user quota <name> <bytes>` — set per-user quota (0 = unlimited).
// =============================================================================

func runUserQuota(args []string) error {
	fs := flag.NewFlagSet("user quota", flag.ExitOnError)
	_ = fs.Parse(args)
	if fs.NArg() < 2 {
		return fmt.Errorf("usage: forged user quota <username> <bytes-or-human>\n" +
			"  examples:\n    forged user quota alice 0\n    forged user quota alice 5GB\n    forged user quota alice 100MB")
	}
	st, _, err := openStore()
	if err != nil {
		return err
	}
	defer st.Close()
	u, err := st.GetUserByUsername(context.Background(), fs.Arg(0))
	if err != nil {
		return fmt.Errorf("user not found: %s", fs.Arg(0))
	}
	bytes, err := parseHumanBytes(fs.Arg(1))
	if err != nil {
		return err
	}
	if err := st.SetUserQuota(context.Background(), u.ID, bytes); err != nil {
		return err
	}
	if bytes == 0 {
		fmt.Printf("user %q quota: unlimited\n", u.Username)
	} else {
		fmt.Printf("user %q quota: %d bytes (%s)\n", u.Username, bytes, fs.Arg(1))
	}
	return nil
}

// parseHumanBytes accepts "5GB", "100M", "12345" → bytes.
func parseHumanBytes(s string) (int64, error) {
	s = strings.TrimSpace(strings.ToUpper(s))
	if s == "" {
		return 0, fmt.Errorf("empty size")
	}
	mult := int64(1)
	switch {
	case strings.HasSuffix(s, "TB"):
		mult, s = 1<<40, strings.TrimSuffix(s, "TB")
	case strings.HasSuffix(s, "GB"):
		mult, s = 1<<30, strings.TrimSuffix(s, "GB")
	case strings.HasSuffix(s, "MB"):
		mult, s = 1<<20, strings.TrimSuffix(s, "MB")
	case strings.HasSuffix(s, "KB"):
		mult, s = 1<<10, strings.TrimSuffix(s, "KB")
	case strings.HasSuffix(s, "T"):
		mult, s = 1<<40, strings.TrimSuffix(s, "T")
	case strings.HasSuffix(s, "G"):
		mult, s = 1<<30, strings.TrimSuffix(s, "G")
	case strings.HasSuffix(s, "M"):
		mult, s = 1<<20, strings.TrimSuffix(s, "M")
	case strings.HasSuffix(s, "K"):
		mult, s = 1<<10, strings.TrimSuffix(s, "K")
	}
	n, err := strconv.ParseInt(strings.TrimSpace(s), 10, 64)
	if err != nil {
		return 0, fmt.Errorf("parse size %q: %w", s, err)
	}
	return n * mult, nil
}

// =============================================================================
// `forged repo archive <owner>/<name>` — toggle archived flag (read-only repo).
// =============================================================================

func runRepoArchive(args []string) error {
	if len(args) < 1 {
		return fmt.Errorf("usage: forged repo archive <owner>/<name>")
	}
	parts := strings.SplitN(args[0], "/", 2)
	if len(parts) != 2 {
		return fmt.Errorf("expected owner/name")
	}
	st, cfg, err := openStore()
	if err != nil {
		return err
	}
	defer st.Close()
	r, err := st.GetRepo(context.Background(), parts[0], parts[1])
	if err != nil {
		return fmt.Errorf("repo not found")
	}
	location, err := lockCLIRepoLocation(cfg, st, r)
	if err != nil {
		return err
	}
	defer location.Close()
	if err := st.SetArchived(context.Background(), r.ID, true); err != nil {
		return err
	}
	fmt.Printf("archived %s/%s\n", parts[0], parts[1])
	return nil
}

// =============================================================================
// `forged repo unarchive <owner>/<name>`
// =============================================================================

func runRepoUnarchive(args []string) error {
	if len(args) < 1 {
		return fmt.Errorf("usage: forged repo unarchive <owner>/<name>")
	}
	parts := strings.SplitN(args[0], "/", 2)
	if len(parts) != 2 {
		return fmt.Errorf("expected owner/name")
	}
	st, cfg, err := openStore()
	if err != nil {
		return err
	}
	defer st.Close()
	r, err := st.GetRepo(context.Background(), parts[0], parts[1])
	if err != nil {
		return fmt.Errorf("repo not found")
	}
	location, err := lockCLIRepoLocation(cfg, st, r)
	if err != nil {
		return err
	}
	defer location.Close()
	if err := st.SetArchived(context.Background(), r.ID, false); err != nil {
		return err
	}
	fmt.Printf("unarchived %s/%s\n", parts[0], parts[1])
	return nil
}

// =============================================================================
// `forged repo transfer <owner>/<name> <new-owner>` — move ownership.
// =============================================================================

func runRepoTransfer(args []string) error {
	if len(args) < 2 {
		return fmt.Errorf("usage: forged repo transfer <owner>/<name> <new-owner>")
	}
	parts := strings.SplitN(args[0], "/", 2)
	if len(parts) != 2 {
		return fmt.Errorf("expected owner/name")
	}
	st, cfg, err := openStore()
	if err != nil {
		return err
	}
	defer st.Close()
	r, err := st.GetRepo(context.Background(), parts[0], parts[1])
	if err != nil {
		return fmt.Errorf("repo not found")
	}
	newOwner, err := st.GetUserByUsername(context.Background(), args[1])
	if err != nil {
		return fmt.Errorf("destination user not found: %s", args[1])
	}
	if newOwner.ID == r.OwnerID {
		return fmt.Errorf("repo already owned by %s", args[1])
	}
	location, err := lockCLIRepoLocation(cfg, st, r)
	if err != nil {
		return err
	}
	defer location.Close()
	// Move on-disk dir.
	oldPath := fmt.Sprintf("%s/%s/%s.git", cfg.ReposDir(), parts[0], parts[1])
	newPath := fmt.Sprintf("%s/%s/%s.git", cfg.ReposDir(), newOwner.Username, parts[1])
	if err := os.MkdirAll(fmt.Sprintf("%s/%s", cfg.ReposDir(), newOwner.Username), 0o755); err != nil {
		return err
	}
	if err := os.Rename(oldPath, newPath); err != nil {
		return fmt.Errorf("move on-disk repo: %w", err)
	}
	// Update DB. (TransferRepo is the existing helper.)
	if err := st.TransferRepo(context.Background(), r.ID, newOwner.ID, nil); err != nil {
		// Try to roll the disk move back so DB and disk match.
		_ = os.Rename(newPath, oldPath)
		return err
	}
	fmt.Printf("transferred %s/%s → %s/%s\n", parts[0], parts[1], newOwner.Username, parts[1])
	return nil
}

// =============================================================================
// `forged audit tail [--n=200]` — print recent audit events.
// =============================================================================

func runAuditTail(args []string) error {
	fs := flag.NewFlagSet("audit tail", flag.ExitOnError)
	limit := fs.Int("n", 50, "how many events to print")
	since := fs.String("since", "", "ISO 8601 timestamp; events on/after this are shown")
	action := fs.String("action", "", "filter by action prefix (e.g. 'repo.delete')")
	_ = fs.Parse(args)

	st, _, err := openStore()
	if err != nil {
		return err
	}
	defer st.Close()

	filter := struct {
		Action string
		Since  time.Time
		Limit  int
	}{Action: *action, Limit: *limit}
	if *since != "" {
		t, err := time.Parse(time.RFC3339, *since)
		if err != nil {
			return fmt.Errorf("--since must be RFC3339 (e.g. 2026-04-30T00:00:00Z): %w", err)
		}
		filter.Since = t
	}
	rows, err := st.ListAuditEvents(context.Background(), store.AuditFilter{
		Action: filter.Action,
		Since:  filter.Since,
		Limit:  filter.Limit,
	})
	if err != nil {
		return err
	}
	tw := tabwriter.NewWriter(os.Stdout, 0, 4, 2, ' ', 0)
	fmt.Fprintln(tw, "TIME\tACTOR\tACTION\tTARGET\tIP\tDETAIL")
	for i := len(rows) - 1; i >= 0; i-- { // reverse so oldest prints first
		ev := rows[i]
		fmt.Fprintf(tw, "%s\t%s\t%s\t%s/%d\t%s\t%s\n",
			ev.TS.Local().Format("2006-01-02 15:04:05"),
			nonEmpty2(ev.ActorName, "(system)"),
			ev.Action,
			ev.TargetType, ev.TargetID,
			ev.IP,
			truncate2(ev.Detail, 60),
		)
	}
	return tw.Flush()
}

func nonEmpty2(a, b string) string {
	if a != "" {
		return a
	}
	return b
}
func truncate2(s string, n int) string {
	if len(s) <= n {
		return s
	}
	return s[:n] + "…"
}
