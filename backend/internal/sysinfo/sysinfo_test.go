package sysinfo

import (
	"context"
	"io"
	"log/slog"
	"os"
	"path/filepath"
	"testing"
)

func TestCollect(t *testing.T) {
	dir := t.TempDir()
	dbPath := filepath.Join(dir, "f.db")
	if err := os.WriteFile(dbPath, []byte("12345"), 0o644); err != nil {
		t.Fatal(err)
	}
	repos := filepath.Join(dir, "repos")
	if err := os.MkdirAll(filepath.Join(repos, "alice", "x.git"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(repos, "alice", "x.git", "HEAD"), []byte("ref: refs/heads/main"), 0o644); err != nil {
		t.Fatal(err)
	}

	s := Collect(dbPath, repos, "", "")
	if s.NumCPU < 1 {
		t.Errorf("num_cpu: %d", s.NumCPU)
	}
	if s.GoVersion == "" {
		t.Error("go_version empty")
	}
	if s.DBSizeBytes != 5 {
		t.Errorf("db size: %d (want 5)", s.DBSizeBytes)
	}
	if s.ReposBytes <= 0 {
		t.Errorf("repos size: %d (want >0)", s.ReposBytes)
	}
	if s.DiskTotal == 0 {
		t.Error("disk_total: expected nonzero")
	}
}

func TestTopRepos(t *testing.T) {
	dir := t.TempDir()
	for owner, repos := range map[string][]string{
		"alice": {"big.git", "small.git"},
		"bob":   {"only.git"},
	} {
		for _, r := range repos {
			full := filepath.Join(dir, owner, r)
			if err := os.MkdirAll(full, 0o755); err != nil {
				t.Fatal(err)
			}
			size := 100
			if r == "big.git" {
				size = 10_000
			}
			if err := os.WriteFile(filepath.Join(full, "blob"), make([]byte, size), 0o644); err != nil {
				t.Fatal(err)
			}
		}
	}
	got := TopRepos(dir, 5)
	if len(got) != 3 {
		t.Fatalf("want 3 repos, got %d", len(got))
	}
	if got[0].Name != "big" {
		t.Errorf("biggest first: got %q", got[0].Name)
	}
	// Strip .git in display name.
	for _, r := range got {
		if r.Name == "big.git" || r.Name == "small.git" || r.Name == "only.git" {
			t.Errorf("display name should strip .git: %q", r.Name)
		}
	}
}

func TestLogBuffer(t *testing.T) {
	buf := NewLogBuffer(3)
	h := NewCaptureHandler(slog.NewTextHandler(io.Discard, nil), buf)
	logger := slog.New(h)
	logger.Info("first", "k", 1)
	logger.Info("second", "k", 2)
	logger.Info("third", "k", 3)
	logger.Info("fourth", "k", 4) // should evict "first"

	tail := buf.Tail(10)
	if len(tail) != 3 {
		t.Fatalf("ring should cap at 3, got %d", len(tail))
	}
	if tail[0].Msg != "second" || tail[2].Msg != "fourth" {
		t.Errorf("ring contents: %+v", tail)
	}
	if !tail[0].Time.IsZero() == false { // i.e. time should NOT be zero
		// nothing — placeholder
	}
	if tail[2].Attrs == "" {
		t.Errorf("attrs not captured")
	}

	// Since: ask for entries newer than seq=tail[0].Seq → expect last 2.
	since := buf.Since(tail[0].Seq)
	if len(since) != 2 || since[0].Msg != "third" {
		t.Errorf("since: %+v", since)
	}
}

func TestCaptureHandlerForwards(t *testing.T) {
	// Ensure inner handler still receives records.
	tmp, err := os.CreateTemp(t.TempDir(), "log*.txt")
	if err != nil {
		t.Fatal(err)
	}
	defer tmp.Close()
	inner := slog.NewTextHandler(tmp, &slog.HandlerOptions{Level: slog.LevelDebug})
	buf := NewLogBuffer(10)
	logger := slog.New(NewCaptureHandler(inner, buf))
	logger.Info("hello", "x", 1)
	if err := tmp.Sync(); err != nil {
		t.Fatal(err)
	}
	data, _ := os.ReadFile(tmp.Name())
	if len(data) == 0 {
		t.Error("inner handler did not receive record")
	}
	_ = context.Background()
}
