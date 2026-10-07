package http

import (
	"context"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"testing"

	"github.com/fengwenxuan/forged/internal/backup"
	"github.com/fengwenxuan/forged/internal/store"
)

// forgedMetricRef matches forged_* metric names inside PromQL expressions.
// Other names in the deploy files (up, probe_*, node_*, litestream_*) come
// from Prometheus itself, blackbox/node exporters, or Litestream.
var forgedMetricRef = regexp.MustCompile(`\bforged_[a-z0-9_]+\b`)

// scrapeMetrics returns the sample values on /metrics keyed by the full
// series ("name{labels}" or "name").
func scrapeMetrics(t *testing.T, th *testHarness) map[string]string {
	t.Helper()
	status, body := th.req("GET", "/metrics", nil, nil)
	if status != 200 {
		t.Fatalf("/metrics: %d", status)
	}
	out := map[string]string{}
	for _, line := range strings.Split(string(body), "\n") {
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		i := strings.LastIndexByte(line, ' ')
		if i < 0 {
			t.Fatalf("malformed exposition line %q", line)
		}
		out[line[:i]] = line[i+1:]
	}
	return out
}

func seriesName(series string) string {
	if i := strings.IndexByte(series, '{'); i >= 0 {
		return series[:i]
	}
	return series
}

// TestMetrics_DeployFilesReferenceOnlyExportedMetrics guards against drift
// between /metrics and deploy/prometheus-alerts.yml + deploy/grafana-dashboard.json:
// every forged_* name an alert or panel queries must actually be exported.
func TestMetrics_DeployFilesReferenceOnlyExportedMetrics(t *testing.T) {
	th := newTestHarnessWithCI(t)
	// Per-sink series only exist for enabled sinks; configure one.
	if _, err := th.store.CreateAuditSink(context.Background(), store.AuditSink{
		Kind: "file", Target: filepath.Join(t.TempDir(), "audit.log"), Enabled: true,
	}); err != nil {
		t.Fatal(err)
	}

	exported := map[string]bool{}
	for series := range scrapeMetrics(t, th) {
		exported[seriesName(series)] = true
	}

	deployDir := filepath.Join("..", "..", "..", "deploy")
	refs := map[string][]string{}
	for _, f := range []string{"prometheus-alerts.yml", "grafana-dashboard.json"} {
		raw, err := os.ReadFile(filepath.Join(deployDir, f))
		if err != nil {
			t.Fatalf("read %s: %v", f, err)
		}
		for _, name := range forgedMetricRef.FindAllString(string(raw), -1) {
			refs[name] = append(refs[name], f)
		}
	}
	if len(refs) == 0 {
		t.Fatal("no forged_* metric references found in deploy files; regexp or paths broken")
	}
	var missing []string
	for name, files := range refs {
		if !exported[name] {
			missing = append(missing, name+" (in "+strings.Join(files, ", ")+")")
		}
	}
	sort.Strings(missing)
	if len(missing) > 0 {
		t.Fatalf("deploy files reference metrics /metrics does not export:\n  %s", strings.Join(missing, "\n  "))
	}
}

func TestMetrics_FailedLoginsAndBackupTimestamp(t *testing.T) {
	th := newTestHarness(t)
	th.createUser("mallory", "correct-horse-battery", false)

	before := scrapeMetrics(t, th)
	for i := 0; i < 3; i++ {
		status, _ := th.req("POST", "/api/auth/login", nil,
			map[string]string{"username": "mallory", "password": "wrong-password"})
		if status != 401 {
			t.Fatalf("bad login: status %d, want 401", status)
		}
	}
	th.loginAs("mallory", "correct-horse-battery") // success must not count

	after := scrapeMetrics(t, th)
	b, _ := strconv.Atoi(before["forged_login_attempts_failed_total"])
	a, _ := strconv.Atoi(after["forged_login_attempts_failed_total"])
	if a-b != 3 {
		t.Fatalf("forged_login_attempts_failed_total went %d -> %d, want +3", b, a)
	}

	// A backup written into the backups dir is reflected in the gauge.
	path, err := backup.Create(context.Background(), th.h.dataDir, th.h.backupsDir)
	if err != nil {
		t.Fatal(err)
	}
	fi, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	got, _ := strconv.ParseInt(scrapeMetrics(t, th)["forged_last_backup_seconds"], 10, 64)
	if got < fi.ModTime().Unix() {
		t.Fatalf("forged_last_backup_seconds = %d, want >= %d", got, fi.ModTime().Unix())
	}
}

func TestMetrics_AuditSinkTimestampsPerSink(t *testing.T) {
	th := newTestHarness(t)
	ctx := context.Background()
	id, err := th.store.CreateAuditSink(ctx, store.AuditSink{Kind: "webhook", Target: "http://127.0.0.1:1/x", Enabled: true})
	if err != nil {
		t.Fatal(err)
	}
	th.store.MarkAuditSinkErr(ctx, id, "connection refused")

	m := scrapeMetrics(t, th)
	key := `{sink="` + strconv.FormatInt(id, 10) + `",kind="webhook"}`
	okTS, _ := strconv.ParseInt(m["forged_audit_sink_last_ok_seconds"+key], 10, 64)
	errTS, _ := strconv.ParseInt(m["forged_audit_sink_last_error_seconds"+key], 10, 64)
	if okTS != 0 || errTS == 0 {
		t.Fatalf("after failure: last_ok=%d last_error=%d, want 0 and >0", okTS, errTS)
	}
	// This is the AuditSinkFailing alert condition.
	if !(errTS > okTS) {
		t.Fatal("alert condition last_error > last_ok should hold")
	}
}

// TestSystemBackupList_VerifiesEncryptedArchives: the admin backups list
// must show .tar.gz.enc archives and verify them with the configured
// passphrase (they used to be invisible, so they could not be downloaded,
// deleted or pruned either).
func TestSystemBackupList_VerifiesEncryptedArchives(t *testing.T) {
	th := newTestHarness(t)
	th.createUser("root", "root-password-123", true)
	sess := th.loginAs("root", "root-password-123")
	th.h.backupPass = "s3cret-pass"

	status, raw := th.req("POST", "/api/admin/system/backups", sess, nil)
	if status != 201 {
		t.Fatalf("create backup: %d %s", status, raw)
	}
	var files []backup.File
	if status := th.reqJSON("GET", "/api/admin/system/backups?verify=1", sess, nil, &files); status != 200 {
		t.Fatalf("list: %d", status)
	}
	if len(files) != 1 || !files[0].Encrypted || !strings.HasSuffix(files[0].Name, ".tar.gz.enc") {
		t.Fatalf("encrypted backup not listed: %+v", files)
	}
	if !files[0].Healthy || files[0].Entries == 0 {
		t.Fatalf("encrypted backup failed verify: %+v", files[0])
	}

	// Wrong passphrase: verify must flag the archive unhealthy.
	th.h.backupPass = "wrong"
	files = nil
	th.reqJSON("GET", "/api/admin/system/backups?verify=1", sess, nil, &files)
	if len(files) != 1 || files[0].Healthy || !strings.Contains(files[0].Error, "wrong passphrase") {
		t.Fatalf("wrong passphrase not detected: %+v", files)
	}

	// Encrypted archives are addressable by the download endpoint.
	if status, _ := th.req("GET", "/api/admin/system/backups/"+files[0].Name+"/download", sess, nil); status != 200 {
		t.Fatalf("download encrypted backup: %d", status)
	}
}
