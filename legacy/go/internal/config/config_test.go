package config

import (
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/pem"
	"math"
	"math/big"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"
)

func TestDBDSNSelectsWritablePostgresByDefault(t *testing.T) {
	t.Setenv("PGTARGETSESSIONATTRS", "")
	cfg := Default()
	base := "postgres://forged:p%40ss@standby:5432,primary:5433/forge?sslmode=verify-full"
	cfg.DatabaseURL = base
	dsn, err := cfg.DBDSN()
	if err != nil || dsn != base+"&target_session_attrs=read-write" {
		t.Fatalf("writer DSN = %q, err=%v", dsn, err)
	}
	t.Setenv("PGTARGETSESSIONATTRS", "primary")
	dsn, err = cfg.DBDSN()
	if err != nil || dsn != base+"&target_session_attrs=primary" {
		t.Fatalf("libpq environment choice lost: %q, err=%v", dsn, err)
	}
	cfg.DatabaseURL = base + "&target_session_attrs=prefer-standby"
	dsn, err = cfg.DBDSN()
	if err != nil || dsn != cfg.DatabaseURL {
		t.Fatalf("explicit session attributes lost: %q, err=%v", dsn, err)
	}
}

// clearForgedEnv blanks every FORGED_* variable for the duration of the test
// so the developer's shell can't leak into assertions.
func clearForgedEnv(t *testing.T) {
	t.Helper()
	for _, kv := range os.Environ() {
		k, _, _ := strings.Cut(kv, "=")
		if strings.HasPrefix(k, "FORGED_") {
			t.Setenv(k, "")
		}
	}
}

func TestDefault(t *testing.T) {
	c := Default()
	if c.DataDir != "." || c.HTTPAddr != ":8080" || c.SSHAddr != ":2222" {
		t.Fatalf("unexpected addr/dir defaults: %+v", c)
	}
	if !c.CIDocker || c.CIWorkers != 2 {
		t.Fatalf("ci defaults: docker=%v workers=%d", c.CIDocker, c.CIWorkers)
	}
	if c.RateLimitRPS != 30 || c.RateLimitBurst != 60 {
		t.Fatalf("rate limit defaults: %v/%v", c.RateLimitRPS, c.RateLimitBurst)
	}
	if c.BackupScheduleHours != 24 || c.BackupRetainCount != 7 {
		t.Fatalf("backup defaults: %d/%d", c.BackupScheduleHours, c.BackupRetainCount)
	}
	if err := c.Validate(); err != nil {
		t.Fatalf("defaults must validate: %v", err)
	}
}

func TestFromEnv_NoEnvMatchesDefaults(t *testing.T) {
	clearForgedEnv(t)
	c := FromEnv()
	d := Default()
	d.SMTPPort = 587 // FromEnv always fills the submission port
	if !reflect.DeepEqual(c, d) {
		t.Fatalf("FromEnv with empty env diverged from defaults:\n got  %+v\n want %+v", c, d)
	}
}

func TestFromEnv_Overrides(t *testing.T) {
	clearForgedEnv(t)
	env := map[string]string{
		"FORGED_DATA_DIR":              "/srv/forged",
		"FORGED_HTTP_ADDR":             "127.0.0.1:9000",
		"FORGED_SSH_ADDR":              "0.0.0.0:22",
		"FORGED_CI_DOCKER":             "no",
		"FORGED_CI_WORKERS":            "8",
		"FORGED_AI_BASE_URL":           "http://ai.local/v1",
		"FORGED_AI_API_KEY":            "k",
		"FORGED_AI_MODEL":              "m",
		"FORGED_SMTP_HOST":             "smtp.local",
		"FORGED_SMTP_PORT":             "2525",
		"FORGED_SMTP_USERNAME":         "u",
		"FORGED_SMTP_PASSWORD":         "p",
		"FORGED_SMTP_FROM":             "f@x",
		"FORGED_SMTP_TLS":              "1",
		"FORGED_RATE_LIMIT_RPS":        "12.5",
		"FORGED_RATE_LIMIT_BURST":      "40",
		"FORGED_BACKUP_SCHEDULE_HOURS": "0",
		"FORGED_BACKUP_RETAIN":         "3",
		"FORGED_LDAP_URL":              "ldaps://ldap",
		"FORGED_LDAP_STARTTLS":         "true",
		"FORGED_LDAP_INSECURE_TLS":     "1",
		"FORGED_PUBLIC_URL":            "  https://forge.example.com  ",
		"FORGED_SSH_PUBLIC_HOST":       " forge.example.com:22 ",
		"FORGED_TRASH_RETAIN_DAYS":     "10",
		"FORGED_LOG_RETAIN_DAYS":       "11",
		"FORGED_ARTIFACT_RETAIN_DAYS":  "12",
		"FORGED_CACHE_RETAIN_DAYS":     "4",
		"FORGED_BACKUP_TARGETS":        " rsync:bk@host:/b , ,s3:bucket/p ",
		"FORGED_BACKUP_PASSPHRASE":     "secret",
		"FORGED_OIDC_PROVIDERS":        "keycloak, casdoor,,",
		"FORGED_SAML_PROVIDERS":        "okta",
	}
	for k, v := range env {
		t.Setenv(k, v)
	}
	c := FromEnv()
	checks := []struct {
		name      string
		got, want any
	}{
		{"DataDir", c.DataDir, "/srv/forged"},
		{"HTTPAddr", c.HTTPAddr, "127.0.0.1:9000"},
		{"SSHAddr", c.SSHAddr, "0.0.0.0:22"},
		{"CIDocker", c.CIDocker, false},
		{"CIWorkers", c.CIWorkers, 8},
		{"AIBaseURL", c.AIBaseURL, "http://ai.local/v1"},
		{"SMTPPort", c.SMTPPort, 2525},
		{"SMTPUseTLS", c.SMTPUseTLS, true},
		{"RateLimitRPS", c.RateLimitRPS, 12.5},
		{"RateLimitBurst", c.RateLimitBurst, 40.0},
		{"BackupScheduleHours", c.BackupScheduleHours, 0},
		{"BackupRetainCount", c.BackupRetainCount, 3},
		{"LDAPStartTLS", c.LDAPStartTLS, true},
		{"LDAPInsecure", c.LDAPInsecureSkipTLSVerify, true},
		{"PublicURL", c.PublicURL, "https://forge.example.com"},
		{"SSHPublicHost", c.SSHPublicHost, "forge.example.com:22"},
		{"TrashRetainDays", c.TrashRetainDays, 10},
		{"LogRetainDays", c.LogRetainDays, 11},
		{"ArtifactRetainDays", c.ArtifactRetainDays, 12},
		{"CacheRetainDays", c.CacheRetainDays, 4},
		{"BackupTargets", c.BackupTargets, []string{"rsync:bk@host:/b", "s3:bucket/p"}},
		{"BackupPassphrase", c.BackupPassphrase, "secret"},
		{"OIDCProviders", c.OIDCProviders, []string{"keycloak", "casdoor"}},
		{"SAMLProviders", c.SAMLProviders, []string{"okta"}},
	}
	for _, ck := range checks {
		if !reflect.DeepEqual(ck.got, ck.want) {
			t.Errorf("%s = %#v, want %#v", ck.name, ck.got, ck.want)
		}
	}
	if err := c.Validate(); err != nil {
		t.Fatalf("valid env config failed validation: %v", err)
	}
}

func TestFromEnv_InvalidValuesFallBackToDefaults(t *testing.T) {
	cases := []struct {
		env, val string
		check    func(*Config) bool
	}{
		{"FORGED_SMTP_PORT", "abc", func(c *Config) bool { return c.SMTPPort == 587 }},
		{"FORGED_SMTP_PORT", "70000", func(c *Config) bool { return c.SMTPPort == 587 }},
		{"FORGED_SMTP_PORT", "-1", func(c *Config) bool { return c.SMTPPort == 587 }},
		{"FORGED_RATE_LIMIT_RPS", "fast", func(c *Config) bool { return c.RateLimitRPS == 30 }},
		{"FORGED_RATE_LIMIT_RPS", "NaN", func(c *Config) bool { return c.RateLimitRPS == 30 }},
		{"FORGED_RATE_LIMIT_RPS", "+Inf", func(c *Config) bool { return c.RateLimitRPS == 30 }},
		{"FORGED_RATE_LIMIT_RPS", "-5", func(c *Config) bool { return c.RateLimitRPS == 30 }},
		{"FORGED_RATE_LIMIT_BURST", "nan", func(c *Config) bool { return c.RateLimitBurst == 60 }},
		{"FORGED_RATE_LIMIT_BURST", "0", func(c *Config) bool { return c.RateLimitBurst == 60 }},
		{"FORGED_BACKUP_SCHEDULE_HOURS", "-3", func(c *Config) bool { return c.BackupScheduleHours == 24 }},
		{"FORGED_BACKUP_RETAIN", "x", func(c *Config) bool { return c.BackupRetainCount == 7 }},
		{"FORGED_TRASH_RETAIN_DAYS", "-1", func(c *Config) bool { return c.TrashRetainDays == 0 }},
		{"FORGED_CI_WORKERS", "0", func(c *Config) bool { return c.CIWorkers == 2 }},
		{"FORGED_CI_WORKERS", "many", func(c *Config) bool { return c.CIWorkers == 2 }},
		{"FORGED_CI_DOCKER", "maybe", func(c *Config) bool { return c.CIDocker }},
		{"FORGED_SMTP_TLS", "yes-please", func(c *Config) bool { return !c.SMTPUseTLS }},
	}
	for _, tc := range cases {
		t.Run(tc.env+"="+tc.val, func(t *testing.T) {
			clearForgedEnv(t)
			t.Setenv(tc.env, tc.val)
			c := FromEnv()
			if !tc.check(c) {
				t.Fatalf("%s=%q not rejected: %+v", tc.env, tc.val, c)
			}
			if err := c.Validate(); err != nil {
				t.Fatalf("fallback config should validate: %v", err)
			}
		})
	}
}

func TestValidate_Errors(t *testing.T) {
	cases := []struct {
		name    string
		mutate  func(*Config)
		wantSub string
	}{
		{"empty data dir", func(c *Config) { c.DataDir = " " }, "data dir"},
		{"http addr without port", func(c *Config) { c.HTTPAddr = "localhost" }, "http addr"},
		{"http addr bad port", func(c *Config) { c.HTTPAddr = ":http-ish" }, "http addr"},
		{"ssh addr port overflow", func(c *Config) { c.SSHAddr = ":99999" }, "ssh addr"},
		{"zero workers", func(c *Config) { c.CIWorkers = 0 }, "ci workers"},
		{"smtp port", func(c *Config) { c.SMTPHost = "mail"; c.SMTPPort = 0 }, "smtp port"},
		{"nan rps", func(c *Config) { c.RateLimitRPS = math.NaN() }, "rate limit rps"},
		{"inf burst", func(c *Config) { c.RateLimitBurst = math.Inf(1) }, "rate limit burst"},
		{"negative retention", func(c *Config) { c.LogRetainDays = -1 }, "retention"},
		{"public url no scheme", func(c *Config) { c.PublicURL = "forge.example.com" }, "public url"},
		{"public url ftp", func(c *Config) { c.PublicURL = "ftp://forge.example.com" }, "public url"},
		{"backup unknown scheme", func(c *Config) { c.BackupTargets = []string{"gcs:bucket"} }, "backup target"},
		{"backup empty dest", func(c *Config) { c.BackupTargets = []string{"rsync:"} }, "backup target"},
		{"backup option injection", func(c *Config) { c.BackupTargets = []string{"rsync:-e sh -c id"} }, "backup target"},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			c := Default()
			tc.mutate(c)
			err := c.Validate()
			if err == nil {
				t.Fatalf("expected validation error")
			}
			if !strings.Contains(err.Error(), tc.wantSub) {
				t.Fatalf("error %q does not mention %q", err, tc.wantSub)
			}
		})
	}
}

func TestValidate_ReportsAllErrors(t *testing.T) {
	c := Default()
	c.HTTPAddr = "nope"
	c.CIWorkers = -1
	c.PublicURL = "/relative"
	err := c.Validate()
	if err == nil {
		t.Fatal("expected error")
	}
	for _, sub := range []string{"http addr", "ci workers", "public url"} {
		if !strings.Contains(err.Error(), sub) {
			t.Errorf("joined error missing %q: %v", sub, err)
		}
	}
}

// writeTestCAPEM writes a freshly generated self-signed CA certificate as PEM.
func writeTestCAPEM(t *testing.T) string {
	t.Helper()
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	tmpl := &x509.Certificate{
		SerialNumber:          big.NewInt(1),
		Subject:               pkix.Name{CommonName: "forged test ldap ca"},
		NotBefore:             time.Now().Add(-time.Hour),
		NotAfter:              time.Now().Add(time.Hour),
		IsCA:                  true,
		BasicConstraintsValid: true,
		KeyUsage:              x509.KeyUsageCertSign,
	}
	der, err := x509.CreateCertificate(rand.Reader, tmpl, tmpl, &key.PublicKey, key)
	if err != nil {
		t.Fatal(err)
	}
	p := filepath.Join(t.TempDir(), "ca.pem")
	if err := os.WriteFile(p, pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der}), 0o600); err != nil {
		t.Fatal(err)
	}
	return p
}

func TestLDAPCAFile_FromEnvAndLoad(t *testing.T) {
	clearForgedEnv(t)
	caPath := writeTestCAPEM(t)
	t.Setenv("FORGED_LDAP_CA_FILE", "  "+caPath+"  ")
	c := FromEnv()
	if c.LDAPCAFile != caPath {
		t.Fatalf("LDAPCAFile = %q, want %q", c.LDAPCAFile, caPath)
	}
	pool, err := c.LDAPRootCAs()
	if err != nil || pool == nil {
		t.Fatalf("LDAPRootCAs: pool=%v err=%v", pool, err)
	}
	if err := c.Validate(); err != nil {
		t.Fatalf("valid CA file failed validation: %v", err)
	}
}

func TestLDAPCAFile_UnsetUsesSystemPool(t *testing.T) {
	clearForgedEnv(t)
	c := FromEnv()
	pool, err := c.LDAPRootCAs()
	if pool != nil || err != nil {
		t.Fatalf("unset CA file: pool=%v err=%v, want nil/nil", pool, err)
	}
}

func TestLDAPCAFile_ValidateRejectsBadFiles(t *testing.T) {
	dir := t.TempDir()
	notPEM := filepath.Join(dir, "garbage.pem")
	if err := os.WriteFile(notPEM, []byte("not a certificate\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	cases := map[string]struct{ path, wantSub string }{
		"missing file": {filepath.Join(dir, "nope.pem"), "ldap ca file"},
		"not pem":      {notPEM, "no PEM certificates"},
		"directory":    {dir, "ldap ca file"},
	}
	for name, tc := range cases {
		t.Run(name, func(t *testing.T) {
			c := Default()
			c.LDAPCAFile = tc.path
			if _, err := c.LDAPRootCAs(); err == nil {
				t.Fatal("LDAPRootCAs accepted a bad file")
			}
			err := c.Validate()
			if err == nil || !strings.Contains(err.Error(), tc.wantSub) {
				t.Fatalf("Validate error %v does not mention %q", err, tc.wantSub)
			}
		})
	}
}

func TestValidate_AcceptsHostAndEphemeralPorts(t *testing.T) {
	c := Default()
	c.HTTPAddr = "127.0.0.1:0"
	c.SSHAddr = "[::1]:2222"
	c.PublicURL = "http://10.0.0.5:8080/forge"
	c.BackupTargets = []string{"rsync:/mnt/backup", "s3:bucket/prefix"}
	if err := c.Validate(); err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
}

func TestProviderEnv(t *testing.T) {
	clearForgedEnv(t)
	t.Setenv("FORGED_OIDC_MY_IDP_ISSUER", "https://idp")
	t.Setenv("FORGED_OIDC_MY_IDP_CLIENT_ID", "cid")
	t.Setenv("FORGED_OIDC_MY_IDP_CLIENT_SECRET", "sec")
	t.Setenv("FORGED_OIDC_MY_IDP_DISPLAY", "My IdP")
	iss, cid, sec, disp := Default().OIDCProviderEnv("my-idp")
	if iss != "https://idp" || cid != "cid" || sec != "sec" || disp != "My IdP" {
		t.Fatalf("oidc env: %q %q %q %q", iss, cid, sec, disp)
	}

	t.Setenv("FORGED_SAML_OKTA_METADATA_URL", "https://okta/md")
	t.Setenv("FORGED_SAML_OKTA_METADATA_XML", "<x/>")
	t.Setenv("FORGED_SAML_OKTA_ENTITY_ID", "eid")
	t.Setenv("FORGED_SAML_OKTA_DISPLAY", "Okta")
	t.Setenv("FORGED_SAML_OKTA_CERT_PATH", "/c")
	t.Setenv("FORGED_SAML_OKTA_KEY_PATH", "/k")
	u, x, e, d, cp, kp := Default().SAMLProviderEnv("okta")
	if u != "https://okta/md" || x != "<x/>" || e != "eid" || d != "Okta" || cp != "/c" || kp != "/k" {
		t.Fatalf("saml env: %q %q %q %q %q %q", u, x, e, d, cp, kp)
	}
}

func TestPathsDerivedFromDataDir(t *testing.T) {
	c := Default()
	c.DataDir = "/d"
	got := map[string]string{
		c.DBPath():            "/d/forged.db",
		c.ReposDir():          "/d/repos",
		c.HostKeyPath():       "/d/ssh_host_ed25519",
		c.CIWorkDir():         "/d/ci-cache",
		c.ArtifactsDir():      "/d/artifacts",
		c.ReleaseAssetsDir():  "/d/release-assets",
		c.BackupsDir():        "/d/backups",
		c.InternalTokenPath(): "/d/.internal_token",
	}
	for g, w := range got {
		if g != filepath.FromSlash(w) {
			t.Errorf("got %q want %q", g, w)
		}
	}
}

func TestEnsureDirs(t *testing.T) {
	c := Default()
	c.DataDir = filepath.Join(t.TempDir(), "nested", "data")
	if err := c.EnsureDirs(); err != nil {
		t.Fatal(err)
	}
	for _, d := range []string{c.DataDir, c.ReposDir(), c.CIWorkDir(), c.ArtifactsDir(), c.ReleaseAssetsDir(), c.BackupsDir()} {
		if fi, err := os.Stat(d); err != nil || !fi.IsDir() {
			t.Errorf("%s not created: %v", d, err)
		}
	}
	// Idempotent.
	if err := c.EnsureDirs(); err != nil {
		t.Fatal(err)
	}
}

func TestEnsureDirs_FailsWhenDataDirIsFile(t *testing.T) {
	f := filepath.Join(t.TempDir(), "file")
	if err := os.WriteFile(f, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	c := Default()
	c.DataDir = f
	if err := c.EnsureDirs(); err == nil {
		t.Fatal("expected error when data dir is a regular file")
	}
}

func TestInternalToken_CreatedOnceAndReused(t *testing.T) {
	c := Default()
	c.DataDir = t.TempDir()
	tok, err := c.LoadOrCreateInternalToken()
	if err != nil {
		t.Fatal(err)
	}
	if len(tok) != 64 {
		t.Fatalf("token length %d, want 64 hex chars", len(tok))
	}
	fi, err := os.Stat(c.InternalTokenPath())
	if err != nil {
		t.Fatal(err)
	}
	if fi.Mode().Perm() != 0o600 {
		t.Fatalf("token file mode %v, want 0600", fi.Mode().Perm())
	}
	again, err := c.LoadOrCreateInternalToken()
	if err != nil {
		t.Fatal(err)
	}
	if again != tok {
		t.Fatal("token regenerated on second call")
	}
}

func TestInternalToken_ShortTokenReplaced(t *testing.T) {
	c := Default()
	c.DataDir = t.TempDir()
	if err := os.WriteFile(c.InternalTokenPath(), []byte("short\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	tok, err := c.LoadOrCreateInternalToken()
	if err != nil {
		t.Fatal(err)
	}
	if tok == "short" || len(tok) < 32 {
		t.Fatalf("weak token kept: %q", tok)
	}
	fi, _ := os.Stat(c.InternalTokenPath())
	if fi.Mode().Perm() != 0o600 {
		t.Fatalf("rewritten token file mode %v, want 0600", fi.Mode().Perm())
	}
}

func TestInternalToken_ExistingLooseFileTightened(t *testing.T) {
	c := Default()
	c.DataDir = t.TempDir()
	want := strings.Repeat("ab", 32)
	if err := os.WriteFile(c.InternalTokenPath(), []byte(want+"\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	tok, err := c.LoadOrCreateInternalToken()
	if err != nil {
		t.Fatal(err)
	}
	if tok != want {
		t.Fatalf("existing token not reused: %q", tok)
	}
	fi, _ := os.Stat(c.InternalTokenPath())
	if fi.Mode().Perm() != 0o600 {
		t.Fatalf("token file mode %v, want 0600", fi.Mode().Perm())
	}
}

func TestInternalToken_UnwritableDir(t *testing.T) {
	c := Default()
	c.DataDir = filepath.Join(t.TempDir(), "missing")
	if _, err := c.LoadOrCreateInternalToken(); err == nil {
		t.Fatal("expected error writing into a non-existent dir")
	}
}
