package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"gopkg.in/yaml.v3"
)

// Unit coverage for the litestream config builder. The end-to-end proof
// (replicate → restore → forged serves the restored db, against S3 and SFTP)
// lives in scripts/litestream-ha-test.sh.

// lsConfig mirrors the subset of Litestream 0.5's config schema we emit.
type lsConfig struct {
	Addr     string `yaml:"addr"`
	Snapshot struct {
		Interval  string `yaml:"interval"`
		Retention string `yaml:"retention"`
	} `yaml:"snapshot"`
	DBs []struct {
		Path     string           `yaml:"path"`
		Replica  map[string]any   `yaml:"replica"`
		Replicas []map[string]any `yaml:"replicas"`
	} `yaml:"dbs"`
}

func mustBuild(t *testing.T, dbPath, target string, opts replicateOpts) (string, lsConfig) {
	t.Helper()
	out, err := buildLitestreamConfig(dbPath, target, opts)
	if err != nil {
		t.Fatalf("buildLitestreamConfig(%q): %v", target, err)
	}
	var c lsConfig
	if err := yaml.Unmarshal([]byte(out), &c); err != nil {
		t.Fatalf("generated config is not valid YAML: %v\n%s", err, out)
	}
	if len(c.DBs) != 1 {
		t.Fatalf("expected 1 db, got %d:\n%s", len(c.DBs), out)
	}
	return out, c
}

func TestBuildLitestreamConfig_S3(t *testing.T) {
	_, c := mustBuild(t, "/data/forged.db", "s3://my-bucket/path/to/db", replicateOpts{})
	r := c.DBs[0].Replica
	if r["type"] != "s3" || r["bucket"] != "my-bucket" || r["path"] != "path/to/db" {
		t.Errorf("unexpected s3 replica: %v", r)
	}
	if _, ok := r["endpoint"]; ok {
		t.Errorf("plain s3 url must not set endpoint: %v", r)
	}
}

// S3-compatible stores (MinIO, R2, B2…) need endpoint + path-style addressing;
// these ride in the URL query, same names litestream's own URL parser uses.
func TestBuildLitestreamConfig_S3Endpoint(t *testing.T) {
	_, c := mustBuild(t, "/data/forged.db",
		"s3://forged-backup/forged?endpoint=http://127.0.0.1:9100&region=us-east-1&forcePathStyle=true", replicateOpts{})
	r := c.DBs[0].Replica
	want := map[string]any{
		"type": "s3", "bucket": "forged-backup", "path": "forged",
		"endpoint": "http://127.0.0.1:9100", "region": "us-east-1", "force-path-style": true,
	}
	for k, v := range want {
		if r[k] != v {
			t.Errorf("replica[%s] = %v, want %v (all: %v)", k, r[k], v, r)
		}
	}
}

// S3 bucket with no sub-path: `s3://bucket` → no path key.
func TestBuildLitestreamConfig_S3BucketOnly(t *testing.T) {
	_, c := mustBuild(t, "/data/forged.db", "s3://only-bucket", replicateOpts{})
	r := c.DBs[0].Replica
	if r["bucket"] != "only-bucket" {
		t.Errorf("bucket-only replica missing bucket: %v", r)
	}
	if _, ok := r["path"]; ok {
		t.Errorf("bucket-only replica should omit path: %v", r)
	}
}

func TestBuildLitestreamConfig_S3NoBucket(t *testing.T) {
	if _, err := buildLitestreamConfig("/data/forged.db", "s3:///path", replicateOpts{}); err == nil {
		t.Error("expected error for s3 url without bucket")
	}
}

func TestBuildLitestreamConfig_SFTPKey(t *testing.T) {
	hk := "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl"
	out, c := mustBuild(t, "/data/forged.db", "sftp://backup@nas.example.com:2222/srv/backup/forged",
		replicateOpts{SFTPKeyPath: "/etc/forged/id_ed25519", SFTPHostKey: hk})
	r := c.DBs[0].Replica
	want := map[string]any{
		"type": "sftp", "host": "nas.example.com:2222", "user": "backup",
		"path": "/srv/backup/forged", "key-path": "/etc/forged/id_ed25519", "host-key": hk,
	}
	for k, v := range want {
		if r[k] != v {
			t.Errorf("replica[%s] = %v, want %v", k, r[k], v)
		}
	}
	if _, ok := r["url"]; ok {
		t.Errorf("sftp must not set both url and host (litestream rejects it):\n%s", out)
	}
}

// The scp-style `host:/path` spelling (used in older docs) used to be passed
// through verbatim, which made litestream dial "nas:" with an empty port.
func TestBuildLitestreamConfig_SFTPScpStyleHost(t *testing.T) {
	out, c := mustBuild(t, "/data/forged.db", "sftp://backup:s3cret@nas.example.com:/forged", replicateOpts{})
	r := c.DBs[0].Replica
	if r["host"] != "nas.example.com" || r["password"] != "s3cret" || r["path"] != "/forged" {
		t.Errorf("unexpected sftp replica: %v", r)
	}
	if !strings.Contains(out, "host key not pinned") {
		t.Errorf("expected unpinned host-key warning:\n%s", out)
	}
}

func TestBuildLitestreamConfig_SFTPErrors(t *testing.T) {
	cases := map[string]string{
		"no credentials": "sftp://backup@nas/forged",
		"no user":        "sftp://nas/forged",
		"no path":        "sftp://backup:pw@nas",
	}
	for name, target := range cases {
		if _, err := buildLitestreamConfig("/data/forged.db", target, replicateOpts{}); err == nil {
			t.Errorf("%s: expected error for %q", name, target)
		}
	}
}

func TestBuildLitestreamConfig_File(t *testing.T) {
	_, c := mustBuild(t, "/data/forged.db", "file:///mnt/backup/forged", replicateOpts{})
	r := c.DBs[0].Replica
	if r["type"] != "file" || r["path"] != "/mnt/backup/forged" {
		t.Errorf("unexpected file replica: %v", r)
	}
}

// Unknown scheme falls through to the URL passthrough branch.
func TestBuildLitestreamConfig_UnknownSchemeFallsThrough(t *testing.T) {
	_, c := mustBuild(t, "/data/forged.db", "abs://blob/storage", replicateOpts{})
	if c.DBs[0].Replica["url"] != "abs://blob/storage" {
		t.Errorf("fallback url missing: %v", c.DBs[0].Replica)
	}
}

// Paths with spaces / '#' must survive YAML quoting.
func TestBuildLitestreamConfig_DBPathQuoted(t *testing.T) {
	_, c := mustBuild(t, "/var/lib/my forge #1/forged.db", "file:///tmp/forged", replicateOpts{})
	if c.DBs[0].Path != "/var/lib/my forge #1/forged.db" {
		t.Errorf("dbPath mangled: %q", c.DBs[0].Path)
	}
}

// Litestream 0.5 rejects `replicas:` with more than one entry and ignores the
// old per-replica snapshot-interval/retention keys; pin the 0.5 shape.
func TestBuildLitestreamConfig_Litestream05Shape(t *testing.T) {
	out, c := mustBuild(t, "/data/forged.db", "s3://bucket/path", replicateOpts{})
	if c.DBs[0].Replica == nil || len(c.DBs[0].Replicas) != 0 {
		t.Errorf("expected singular `replica:` block:\n%s", out)
	}
	if c.Snapshot.Interval != "24h" || c.Snapshot.Retention != "720h" {
		t.Errorf("snapshot policy wrong: %+v", c.Snapshot)
	}
	if strings.Contains(out, "snapshot-interval") {
		t.Errorf("legacy per-replica snapshot-interval leaked:\n%s", out)
	}
	if c.Addr != "" {
		t.Errorf("addr should be omitted unless --metrics-addr: %q", c.Addr)
	}
}

func TestBuildLitestreamConfig_MetricsAddr(t *testing.T) {
	_, c := mustBuild(t, "/data/forged.db", "file:///tmp/x", replicateOpts{MetricsAddr: ":9090"})
	if c.Addr != ":9090" {
		t.Errorf("addr = %q, want :9090", c.Addr)
	}
}

// The header comment must be present so an operator who finds the config
// in /tmp can trace it back.
func TestBuildLitestreamConfig_HasGeneratedHeader(t *testing.T) {
	out, _ := mustBuild(t, "/data/forged.db", "file:///tmp/x.db", replicateOpts{})
	if !strings.HasPrefix(out, "# Generated by `forged replicate`") {
		t.Errorf("missing generated header: %s", out[:50])
	}
	if !strings.Contains(out, "docs/DEPLOY.md") {
		t.Errorf("missing doc reference: %s", out)
	}
}

func TestReadSSHHostKey(t *testing.T) {
	const key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl"
	dir := t.TempDir()
	for name, content := range map[string]string{
		"authorized": key + " comment\n",
		"keyscan":    "# nas:22 SSH-2.0-OpenSSH_9.6\nnas.example.com " + key + "\n",
	} {
		p := filepath.Join(dir, name)
		if err := os.WriteFile(p, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
		got, err := readSSHHostKey(p)
		if err != nil {
			t.Errorf("%s: %v", name, err)
			continue
		}
		if got != key {
			t.Errorf("%s: got %q want %q", name, got, key)
		}
	}
	bad := filepath.Join(dir, "bad")
	_ = os.WriteFile(bad, []byte("not a key\n"), 0o600)
	if _, err := readSSHHostKey(bad); err == nil {
		t.Error("expected error for garbage host key file")
	}
}
