package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"os"
	"os/signal"
	"syscall"

	"github.com/fengwenxuan/forged/internal/config"
	"github.com/fengwenxuan/forged/internal/store"
)

func runMigrateDB(args []string) error {
	cfg := config.FromEnv()
	flags := flag.NewFlagSet("migrate-db", flag.ContinueOnError)
	dataDir := flags.String("data-dir", cfg.DataDir, "stopped SQLite instance's data directory")
	flags.Usage = func() {
		fmt.Fprintln(flags.Output(), "Usage: FORGED_DATABASE_URL=postgres://... forged migrate-db --data-dir DIR")
		fmt.Fprintln(flags.Output(), "Stop Forge and complete a backup before importing into a fresh PostgreSQL database.")
		flags.PrintDefaults()
	}
	if err := flags.Parse(args); err != nil {
		if errors.Is(err, flag.ErrHelp) {
			return nil
		}
		return err
	}
	if flags.NArg() != 0 || cfg.DatabaseURL == "" {
		return errors.New("set FORGED_DATABASE_URL to the empty PostgreSQL target; see forged migrate-db --help")
	}
	dsn, err := cfg.PostgresDSN()
	if err != nil {
		return err
	}
	cfg.DataDir = *dataDir
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	result, err := store.MigrateSQLiteToPostgres(ctx, cfg.DBPath(), dsn)
	if err != nil {
		return err
	}
	fmt.Printf("Migrated %d rows across %d tables. Keep the SQLite database and original data directory.\n", result.Rows, result.Tables)
	fmt.Println("Start the server with FORGED_DB_DRIVER=postgres and the same FORGED_DATABASE_URL and data directory.")
	return nil
}
