package main

import (
	"archive/tar"
	"compress/gzip"
	"context"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"os"
	"path/filepath"
	"strings"

	"github.com/fengwenxuan/forged/internal/config"
)

// Backup writes a tar.gz of the entire data dir (db + repos + assets + ci-cache + host key + token).
// The output is portable across machines as long as the receiving forged uses the SAME internal token
// (otherwise CI secrets won't decrypt — they're keyed off the token).
func runBackup(args []string) error {
	if len(args) < 1 {
		return errors.New("usage: forged backup <out.tar.gz>")
	}
	outPath := args[0]
	cfg := config.FromEnv()

	if err := backupTo(cfg, outPath); err != nil {
		return err
	}
	slog.Info("backup complete", "out", outPath)
	return nil
}

func backupTo(cfg *config.Config, outPath string) error {
	out, err := os.Create(outPath)
	if err != nil {
		return err
	}
	defer out.Close()
	gw := gzip.NewWriter(out)
	defer gw.Close()
	tw := tar.NewWriter(gw)
	defer tw.Close()

	root := cfg.DataDir
	abs, err := filepath.Abs(root)
	if err != nil {
		return err
	}
	return filepath.Walk(abs, func(path string, info os.FileInfo, err error) error {
		if err != nil {
			return err
		}
		// Skip the output file if it happens to be inside the data dir.
		if absOut, _ := filepath.Abs(outPath); path == absOut {
			return nil
		}
		// Skip CI cache (transient) and the cron's scheduled-runs sqlite locks.
		rel, _ := filepath.Rel(abs, path)
		if rel == "." {
			return nil
		}
		if strings.HasPrefix(rel, "ci-cache/") || strings.HasPrefix(rel, "artifacts/p") {
			return nil
		}
		hdr, err := tar.FileInfoHeader(info, "")
		if err != nil {
			return err
		}
		hdr.Name = rel
		if err := tw.WriteHeader(hdr); err != nil {
			return err
		}
		if !info.Mode().IsRegular() {
			return nil
		}
		f, err := os.Open(path)
		if err != nil {
			return err
		}
		_, err = io.Copy(tw, f)
		f.Close()
		return err
	})
}

// Restore extracts a tar.gz produced by `forged backup` into the configured data dir.
// Refuses to overwrite a non-empty data dir unless --force.
func runRestore(args []string) error {
	if len(args) < 1 {
		return errors.New("usage: forged restore <in.tar.gz> [--force]")
	}
	inPath := args[0]
	force := false
	for _, a := range args[1:] {
		if a == "--force" || a == "-f" {
			force = true
		}
	}
	cfg := config.FromEnv()
	dir := cfg.DataDir
	if !force {
		entries, _ := os.ReadDir(dir)
		non := 0
		for _, e := range entries {
			if !strings.HasPrefix(e.Name(), ".") {
				non++
			}
		}
		if non > 0 {
			return fmt.Errorf("data dir %q is not empty; pass --force to overwrite", dir)
		}
	}
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return err
	}
	if err := restoreFrom(inPath, dir); err != nil {
		return err
	}
	slog.Info("restore complete", "data_dir", dir)
	return nil
}

func restoreFrom(inPath, dir string) error {
	in, err := os.Open(inPath)
	if err != nil {
		return err
	}
	defer in.Close()
	gr, err := gzip.NewReader(in)
	if err != nil {
		return err
	}
	defer gr.Close()
	tr := tar.NewReader(gr)
	for {
		hdr, err := tr.Next()
		if err == io.EOF {
			return nil
		}
		if err != nil {
			return err
		}
		// Reject path traversal.
		if strings.Contains(hdr.Name, "..") {
			continue
		}
		dst := filepath.Join(dir, hdr.Name)
		switch hdr.Typeflag {
		case tar.TypeDir:
			if err := os.MkdirAll(dst, os.FileMode(hdr.Mode)|0o700); err != nil {
				return err
			}
		case tar.TypeReg:
			if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
				return err
			}
			f, err := os.OpenFile(dst, os.O_WRONLY|os.O_CREATE|os.O_TRUNC, os.FileMode(hdr.Mode))
			if err != nil {
				return err
			}
			if _, err := io.Copy(f, tr); err != nil {
				f.Close()
				return err
			}
			f.Close()
		}
	}
}

// Used to silence unused-import warnings in some build paths; called nowhere.
var _ = context.Background
