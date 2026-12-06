package main

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/signal"
	"path/filepath"
	"strings"
	"syscall"

	"github.com/fengwenxuan/forged/internal/objectstore"
	"github.com/fengwenxuan/forged/internal/store"
)

func runMigrateObjects(args []string) error {
	fs := flag.NewFlagSet("migrate-objects", flag.ContinueOnError)
	direction := fs.String("to", "s3", "destination backend: s3 or local")
	if err := fs.Parse(args); err != nil {
		if errors.Is(err, flag.ErrHelp) {
			return nil
		}
		return err
	}
	if fs.NArg() != 0 || (*direction != "s3" && *direction != "local") {
		return errors.New("usage: forged migrate-objects [--data-dir DIR] --to=s3|local")
	}
	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer cancel()
	cfg := cliConfig()
	remote, err := objectstore.NewS3(ctx, objectStorageConfig(cfg))
	if err != nil {
		return err
	}
	if remote == nil {
		return objectstore.ErrUnavailable
	}
	st, err := openConfiguredStore(cfg)
	if err != nil {
		return err
	}
	defer st.Close()
	if err := st.Migrate(ctx); err != nil {
		return err
	}
	toS3 := *direction == "s3"
	lfs, lfsErr := migrateObjectRows(ctx, st, remote, cfg.DataDir, store.LFSObjects, toS3)
	artifacts, artifactErr := migrateObjectRows(ctx, st, remote, cfg.ArtifactsDir(), store.CIArtifacts, toS3)
	assets, assetErr := migrateObjectRows(ctx, st, remote, cfg.ReleaseAssetsDir(), store.ReleaseAssets, toS3)
	fmt.Printf("Moved %d LFS objects and %d CI artifacts and %d release assets to %s. Source copies were retained.\n", lfs, artifacts, assets, *direction)
	return errors.Join(lfsErr, artifactErr, assetErr)
}

func migrateObjectRows(ctx context.Context, db *store.Store, remote objectstore.Store, localDir string, collection store.ObjectCollection, toS3 bool) (int, error) {
	var after int64
	var moved, failed int
	var firstErr error
	for {
		page, err := db.ObjectsToMigrate(ctx, collection, after, 100)
		if err != nil {
			return moved, err
		}
		if len(page) == 0 {
			break
		}
		for _, obj := range page {
			after = obj.ID
			if err := ctx.Err(); err != nil {
				return moved, err
			}
			key, isRemote := strings.CutPrefix(obj.Location, objectstore.RemotePrefix)
			if isRemote == toS3 && (!isRemote || obj.Key == key) {
				continue
			}
			if err := migrateOneObject(ctx, db, remote, localDir, collection, toS3, obj); err != nil {
				failed++
				if firstErr == nil {
					firstErr = fmt.Errorf("record %d: %w", obj.ID, err)
				}
				continue
			}
			moved++
		}
	}
	if firstErr != nil {
		return moved, fmt.Errorf("%d %s could not be migrated: %w", failed, collection, firstErr)
	}
	return moved, nil
}

func migrateOneObject(ctx context.Context, db *store.Store, remote objectstore.Store, localDir string, collection store.ObjectCollection, toS3 bool, obj store.StoredObject) error {
	if obj.Key == "" || obj.Size < 0 {
		return errors.New("invalid source metadata")
	}
	newLocation := obj.LocalKey
	var err error
	if toS3 {
		if strings.HasPrefix(obj.Location, objectstore.RemotePrefix) {
			return errors.New("existing remote object has an invalid location")
		}
		err = copyObjectToS3(ctx, remote, localDir, obj)
		newLocation = objectstore.RemotePrefix + obj.Key
	} else {
		err = copyObjectToLocal(ctx, remote, localDir, obj)
	}
	if err != nil {
		return err
	}
	matched, err := db.SetMigratedObjectLocation(ctx, collection, obj, newLocation)
	if err != nil {
		return err
	}
	if !matched {
		return errors.New("source location changed during the copy")
	}
	return nil
}

func copyObjectToS3(ctx context.Context, remote objectstore.Store, localDir string, obj store.StoredObject) error {
	f, size, err := objectstore.OpenLocal(localDir, obj.LocalKey)
	if err != nil {
		return err
	}
	defer f.Close()
	if size != obj.Size {
		return errors.New("local object size does not match metadata")
	}
	if obj.SHA256 != "" {
		hash := sha256.New()
		if _, err := io.Copy(hash, f); err != nil {
			return err
		}
		if !strings.EqualFold(hex.EncodeToString(hash.Sum(nil)), obj.SHA256) {
			return errors.New("local object does not match its SHA-256")
		}
		if _, err := f.Seek(0, io.SeekStart); err != nil {
			return err
		}
	}
	return remote.Put(ctx, obj.Key, f, size)
}

func copyObjectToLocal(ctx context.Context, remote objectstore.Store, localDir string, obj store.StoredObject) error {
	src, size, err := objectstore.Open(ctx, remote, obj.Location, obj.Key, localDir, obj.LocalKey)
	if err != nil {
		return err
	}
	defer src.Close()
	if size != obj.Size {
		return errors.New("remote object size does not match metadata")
	}
	final := filepath.Join(localDir, filepath.FromSlash(obj.LocalKey))
	if err := os.MkdirAll(filepath.Dir(final), 0o755); err != nil {
		return err
	}
	tmp, err := os.CreateTemp(filepath.Dir(final), ".forged-object-*")
	if err != nil {
		return err
	}
	defer os.Remove(tmp.Name())
	defer tmp.Close()
	hash := sha256.New()
	var dst io.Writer = tmp
	if obj.SHA256 != "" {
		dst = io.MultiWriter(tmp, hash)
	}
	if _, err := io.CopyN(dst, src, size); err != nil {
		return err
	}
	if _, err := io.CopyN(io.Discard, src, 1); !errors.Is(err, io.EOF) {
		return errors.New("remote object does not end at its recorded size")
	}
	if obj.SHA256 != "" && !strings.EqualFold(hex.EncodeToString(hash.Sum(nil)), obj.SHA256) {
		return errors.New("remote LFS object does not match its SHA-256")
	}
	if err := errors.Join(tmp.Sync(), tmp.Close()); err != nil {
		return err
	}
	return os.Rename(tmp.Name(), final)
}
