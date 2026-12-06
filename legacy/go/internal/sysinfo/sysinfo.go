// Package sysinfo collects runtime + host stats for the admin "system" panel.
// No CGO. Linux uses /proc; darwin falls back to runtime-only numbers.
package sysinfo

import (
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"sync"
	"syscall"
	"time"
)

type Stats struct {
	Hostname    string  `json:"hostname"`
	GoVersion   string  `json:"go_version"`
	NumCPU      int     `json:"num_cpu"`
	Goroutines  int     `json:"goroutines"`
	UptimeSec   int64   `json:"uptime_sec"`
	HeapAlloc   uint64  `json:"heap_alloc_bytes"`
	HeapSys     uint64  `json:"heap_sys_bytes"`
	HeapInuse   uint64  `json:"heap_inuse_bytes"`
	StackInuse  uint64  `json:"stack_inuse_bytes"`
	NumGC       uint32  `json:"num_gc"`
	GCPauseMs   float64 `json:"gc_pause_ms_recent"`
	LoadAvg1    float64 `json:"load_avg_1"`
	LoadAvg5    float64 `json:"load_avg_5"`
	LoadAvg15   float64 `json:"load_avg_15"`
	DiskTotal   uint64  `json:"disk_total_bytes"`
	DiskFree    uint64  `json:"disk_free_bytes"`
	DiskUsed    uint64  `json:"disk_used_bytes"`
	DiskUsedPct float64 `json:"disk_used_pct"`
	DBSizeBytes int64   `json:"db_size_bytes"`
	ReposBytes  int64   `json:"repos_bytes"`
	AssetsBytes int64   `json:"assets_bytes"`
	ArtifactsB  int64   `json:"artifacts_bytes"`
	StartedAt   string  `json:"started_at"`
}

var startedAt = time.Now()

// Collect snapshots the runtime + host. dbPath/dirs may be empty.
func Collect(dbPath, reposDir, assetsDir, artifactsDir string) Stats {
	var ms runtime.MemStats
	runtime.ReadMemStats(&ms)
	host, _ := os.Hostname()

	s := Stats{
		Hostname:   host,
		GoVersion:  runtime.Version(),
		NumCPU:     runtime.NumCPU(),
		Goroutines: runtime.NumGoroutine(),
		UptimeSec:  int64(time.Since(startedAt).Seconds()),
		HeapAlloc:  ms.HeapAlloc,
		HeapSys:    ms.HeapSys,
		HeapInuse:  ms.HeapInuse,
		StackInuse: ms.StackInuse,
		NumGC:      ms.NumGC,
		StartedAt:  startedAt.UTC().Format(time.RFC3339),
	}
	if ms.NumGC > 0 {
		// Most-recent pause (ns → ms)
		idx := (ms.NumGC + 255) % 256
		s.GCPauseMs = float64(ms.PauseNs[idx]) / 1e6
	}
	if l1, l5, l15, ok := loadavg(); ok {
		s.LoadAvg1, s.LoadAvg5, s.LoadAvg15 = l1, l5, l15
	}

	if reposDir != "" {
		if total, free, err := diskUsage(reposDir); err == nil {
			s.DiskTotal = total
			s.DiskFree = free
			s.DiskUsed = total - free
			if total > 0 {
				s.DiskUsedPct = float64(s.DiskUsed) / float64(total) * 100
			}
		}
	}
	if dbPath != "" {
		if fi, err := os.Stat(dbPath); err == nil {
			s.DBSizeBytes = fi.Size()
		}
	}
	if reposDir != "" {
		s.ReposBytes = walkSize(reposDir)
	}
	if assetsDir != "" {
		s.AssetsBytes = walkSize(assetsDir)
	}
	if artifactsDir != "" {
		s.ArtifactsB = walkSize(artifactsDir)
	}
	return s
}

// diskUsage returns (total, free) bytes for the filesystem containing path.
func diskUsage(path string) (uint64, uint64, error) {
	var st syscall.Statfs_t
	if err := syscall.Statfs(path, &st); err != nil {
		return 0, 0, err
	}
	bsize := uint64(st.Bsize)
	return uint64(st.Blocks) * bsize, uint64(st.Bavail) * bsize, nil
}

func walkSize(root string) int64 {
	var total int64
	_ = filepath.WalkDir(root, func(_ string, d os.DirEntry, err error) error {
		if err != nil {
			return nil // ignore unreadable entries
		}
		if d.IsDir() {
			return nil
		}
		if fi, err := d.Info(); err == nil {
			total += fi.Size()
		}
		return nil
	})
	return total
}

// RepoSize is one row in the storage breakdown table.
type RepoSize struct {
	Owner string `json:"owner"`
	Name  string `json:"name"`
	Bytes int64  `json:"bytes"`
}

// TopRepos walks <reposDir>/<owner>/<name>.git and returns the largest N.
func TopRepos(reposDir string, n int) []RepoSize {
	if reposDir == "" {
		return nil
	}
	entries, err := os.ReadDir(reposDir)
	if err != nil {
		return nil
	}
	var out []RepoSize
	for _, owner := range entries {
		if !owner.IsDir() {
			continue
		}
		ownerPath := filepath.Join(reposDir, owner.Name())
		repos, err := os.ReadDir(ownerPath)
		if err != nil {
			continue
		}
		for _, repo := range repos {
			if !repo.IsDir() {
				continue
			}
			name := repo.Name()
			// repos are stored as "<name>.git"
			displayName := name
			if len(name) > 4 && name[len(name)-4:] == ".git" {
				displayName = name[:len(name)-4]
			}
			out = append(out, RepoSize{
				Owner: owner.Name(),
				Name:  displayName,
				Bytes: walkSize(filepath.Join(ownerPath, name)),
			})
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Bytes > out[j].Bytes })
	if n > 0 && len(out) > n {
		out = out[:n]
	}
	return out
}

// CachedTopRepos memoizes TopRepos for `ttl` to keep admin polling cheap.
type RepoSizeCache struct {
	mu    sync.Mutex
	at    time.Time
	value []RepoSize
	ttl   time.Duration
	dir   string
	limit int
}

func NewRepoSizeCache(dir string, limit int, ttl time.Duration) *RepoSizeCache {
	return &RepoSizeCache{dir: dir, limit: limit, ttl: ttl}
}

func (c *RepoSizeCache) Get() []RepoSize {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.value != nil && time.Since(c.at) < c.ttl {
		return c.value
	}
	c.value = TopRepos(c.dir, c.limit)
	c.at = time.Now()
	return c.value
}

func (c *RepoSizeCache) Invalidate() {
	c.mu.Lock()
	c.value = nil
	c.mu.Unlock()
}
