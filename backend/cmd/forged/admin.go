package main

import (
	"context"
	"flag"
	"fmt"
	"log/slog"
	"os"
	"strings"
	"text/tabwriter"
	"time"

	"github.com/fengwenxuan/forged/internal/config"
	"github.com/fengwenxuan/forged/internal/store"
)

// peekDataDir scans os.Args for `--data-dir=PATH` / `--data-dir PATH`
// (and `-data-dir` variants) without disturbing the per-subcommand FlagSet
// downstream. If found, returns the value; else "".
//
// Why: the user-facing admin commands (`forged user quota …`, `forged repo
// list`, etc.) all open the store via openStore(). Each subcommand uses its
// own FlagSet that doesn't include --data-dir, so passing it on the CLI used
// to silently fall through to FromEnv() and open ./forged.db in the cwd —
// surprising the admin who explicitly pointed at a different deployment.
// stripDataDirFlag returns args with `--data-dir=...` / `-data-dir=...` and
// the two-arg `--data-dir <path>` / `-data-dir <path>` forms removed.
func stripDataDirFlag(args []string) []string {
	out := make([]string, 0, len(args))
	for i := 0; i < len(args); i++ {
		a := args[i]
		switch {
		case strings.HasPrefix(a, "--data-dir=") || strings.HasPrefix(a, "-data-dir="):
			continue
		case a == "--data-dir" || a == "-data-dir":
			i++ // skip the value too
			continue
		}
		out = append(out, a)
	}
	return out
}

func peekDataDir() string {
	for i, a := range os.Args {
		switch {
		case a == "--data-dir" || a == "-data-dir":
			if i+1 < len(os.Args) {
				return os.Args[i+1]
			}
		case strings.HasPrefix(a, "--data-dir="):
			return strings.TrimPrefix(a, "--data-dir=")
		case strings.HasPrefix(a, "-data-dir="):
			return strings.TrimPrefix(a, "-data-dir=")
		}
	}
	return ""
}

// resolveDataDir returns the data dir a CLI subcommand should use: its own
// --data-dir flag value if set, else --data-dir anywhere on the command line
// (main() strips it from the subcommand's args, so the FlagSet usually never
// sees it), else "" meaning "use $FORGED_DATA_DIR / the default".
func resolveDataDir(flagVal string) string {
	if flagVal != "" {
		return flagVal
	}
	return peekDataDir()
}

// cliConfig is config.FromEnv() with --data-dir applied. Every subcommand
// that touches the data dir goes through this (or openStore) so the flag
// and FORGED_DATA_DIR behave identically everywhere.
func cliConfig() *config.Config {
	cfg := config.FromEnv()
	if dd := resolveDataDir(""); dd != "" {
		cfg.DataDir = dd
	}
	return cfg
}

func openStore() (*store.Store, *config.Config, error) {
	cfg := cliConfig()
	st, err := openConfiguredStore(cfg)
	if err != nil {
		return nil, nil, err
	}
	if err := st.Migrate(context.Background()); err != nil {
		st.Close()
		return nil, nil, err
	}
	return st, cfg, nil
}

func runUser(args []string) error {
	if len(args) < 1 {
		return fmt.Errorf("usage: forged user (add|list|delete|passwd|disable|enable|quota) [args...]")
	}
	switch args[0] {
	case "add":
		return runUserAdd(args[1:])
	case "list":
		return runUserList()
	case "delete", "rm":
		return runUserDelete(args[1:])
	case "passwd":
		return runUserPasswd(args[1:])
	case "disable":
		return runUserDisable(args[1:])
	case "enable":
		return runUserEnable(args[1:])
	case "quota":
		return runUserQuota(args[1:])
	default:
		return fmt.Errorf("unknown subcommand %q", args[0])
	}
}

func runUserAdd(args []string) error {
	if len(args) < 1 {
		return fmt.Errorf("usage: forged user add <username> [--email=...] [--admin]")
	}
	username := args[0]
	fs := flag.NewFlagSet("user-add", flag.ExitOnError)
	email := fs.String("email", username+"@localhost", "email")
	admin := fs.Bool("admin", false, "make admin")
	_ = fs.Parse(args[1:])

	st, _, err := openStore()
	if err != nil {
		return err
	}
	defer st.Close()

	password, err := promptPassword(fmt.Sprintf("Set password for %q: ", username))
	if err != nil {
		return err
	}
	uid, err := st.CreateUser(context.Background(), username, *email, password, *admin)
	if err != nil {
		return err
	}
	slog.Info("user created", "id", uid, "username", username, "admin", *admin)
	return nil
}

func runUserList() error {
	st, _, err := openStore()
	if err != nil {
		return err
	}
	defer st.Close()
	users, err := st.ListUsers(context.Background())
	if err != nil {
		return err
	}
	tw := tabwriter.NewWriter(os.Stdout, 0, 4, 2, ' ', 0)
	fmt.Fprintln(tw, "ID\tUSERNAME\tEMAIL\tADMIN\tCREATED")
	for _, u := range users {
		adminStr := "no"
		if u.IsAdmin {
			adminStr = "yes"
		}
		fmt.Fprintf(tw, "%d\t%s\t%s\t%s\t%s\n", u.ID, u.Username, u.Email, adminStr, u.CreatedAt.Format("2006-01-02"))
	}
	return tw.Flush()
}

func runUserDelete(args []string) error {
	if len(args) < 1 {
		return fmt.Errorf("usage: forged user delete <username>")
	}
	st, _, err := openStore()
	if err != nil {
		return err
	}
	defer st.Close()
	u, err := st.GetUserByUsername(context.Background(), args[0])
	if err != nil {
		return fmt.Errorf("user not found")
	}
	_, err = st.DB().ExecContext(context.Background(), `DELETE FROM users WHERE id = ?`, u.ID)
	if err != nil {
		return err
	}
	slog.Info("user deleted", "id", u.ID, "username", u.Username)
	return nil
}

func runUserPasswd(args []string) error {
	if len(args) < 1 {
		return fmt.Errorf("usage: forged user passwd <username>")
	}
	st, _, err := openStore()
	if err != nil {
		return err
	}
	defer st.Close()
	u, err := st.GetUserByUsername(context.Background(), args[0])
	if err != nil {
		return fmt.Errorf("user not found")
	}
	pw, err := promptPassword(fmt.Sprintf("New password for %q: ", u.Username))
	if err != nil {
		return err
	}
	hash, err := store.HashPassword(pw)
	if err != nil {
		return err
	}
	_, err = st.DB().ExecContext(context.Background(),
		`UPDATE users SET password_hash = ?, updated_at = ? WHERE id = ?`,
		hash, fmtNow(), u.ID)
	if err != nil {
		return err
	}
	slog.Info("password updated", "username", u.Username)
	return nil
}

func runRepo(args []string) error {
	if len(args) < 1 {
		return fmt.Errorf("usage: forged repo (list|delete|archive|unarchive|transfer) [args...]")
	}
	switch args[0] {
	case "list":
		return runRepoList()
	case "delete", "rm":
		return runRepoDelete(args[1:])
	case "archive":
		return runRepoArchive(args[1:])
	case "unarchive":
		return runRepoUnarchive(args[1:])
	case "transfer":
		return runRepoTransfer(args[1:])
	default:
		return fmt.Errorf("unknown subcommand %q", args[0])
	}
}

func runRepoList() error {
	st, _, err := openStore()
	if err != nil {
		return err
	}
	defer st.Close()
	users, err := st.ListUsers(context.Background())
	if err != nil {
		return err
	}
	tw := tabwriter.NewWriter(os.Stdout, 0, 4, 2, ' ', 0)
	fmt.Fprintln(tw, "ID\tFULL NAME\tVISIBILITY\tDEFAULT BRANCH\tUPDATED")
	for _, u := range users {
		repos, err := st.ListReposByOwner(context.Background(), u.ID)
		if err != nil {
			continue
		}
		for _, r := range repos {
			vis := "public"
			if r.IsPrivate {
				vis = "private"
			}
			fmt.Fprintf(tw, "%d\t%s/%s\t%s\t%s\t%s\n", r.ID, u.Username, r.Name, vis, r.DefaultBranch, r.UpdatedAt.Format("2006-01-02"))
		}
	}
	return tw.Flush()
}

func runRepoDelete(args []string) error {
	if len(args) < 1 {
		return fmt.Errorf("usage: forged repo delete <owner>/<name>")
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
	if err := st.DeleteRepo(context.Background(), r.ID); err != nil {
		return err
	}
	path := fmt.Sprintf("%s/%s/%s.git", cfg.ReposDir(), parts[0], parts[1])
	if err := os.RemoveAll(path); err != nil {
		slog.Warn("on-disk delete failed (DB row removed)", "err", err)
	}
	slog.Info("repo deleted", "owner", parts[0], "name", parts[1])
	return nil
}

func fmtNow() string {
	return time.Now().UTC().Format(time.RFC3339Nano)
}
