package config

import (
	"crypto/rand"
	"crypto/x509"
	"encoding/hex"
	"errors"
	"fmt"
	"math"
	"net"
	"net/netip"
	"net/url"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"
)

type Config struct {
	DataDir                 string
	HTTPAddr                string
	SSHAddr                 string
	CIDocker                bool // if false, local CI runs steps via os/exec instead of Docker
	CIRequireExternalRunner bool
	CIProtectSecrets        bool
	CIWorkers               int
	OSVRescanURL            string
	OSVRescanInterval       time.Duration

	// Database backend. Default is the embedded SQLite file at DBPath().
	// FORGED_DB_DRIVER=postgres + FORGED_DATABASE_URL=postgres://... switches
	// to an external Postgres (pgx, pure Go — still no CGO). Setting only a
	// postgres:// FORGED_DATABASE_URL is enough; the driver is inferred.
	DBDriver    string // "sqlite" | "postgres" ("" = infer from DatabaseURL)
	DatabaseURL string

	AIBaseURL string
	AIAPIKey  string
	AIModel   string

	SMTPHost     string
	SMTPPort     int
	SMTPUsername string
	SMTPPassword string
	SMTPFrom     string
	SMTPUseTLS   bool

	RateLimitRPS      float64
	RateLimitBurst    float64
	TrustedProxyCIDRs []string
	PushMirrorOrigins []string

	// Backup automation. ScheduleHours=0 disables; default 24h. RetainCount=0
	// disables retention pruning; default 7 (keep most recent 7).
	BackupScheduleHours int
	BackupRetainCount   int
	BackupPostgresDump  bool

	// LDAP (optional). All blank = disabled.
	LDAPURL                   string
	LDAPBindDN                string
	LDAPBindPassword          string
	LDAPUserSearchBase        string
	LDAPUserFilter            string
	LDAPEmailAttr             string
	LDAPNameAttr              string
	LDAPUsernameAttr          string
	LDAPStartTLS              bool
	LDAPInsecureSkipTLSVerify bool
	// LDAPCAFile is a PEM bundle (FORGED_LDAP_CA_FILE) used to verify the
	// directory's certificate for ldaps:// and StartTLS when it is issued by
	// a private CA. It replaces the system pool for LDAP; blank = system pool.
	LDAPCAFile string

	// OIDC providers — comma-separated names in FORGED_OIDC_PROVIDERS, e.g.
	// "keycloak,casdoor". For each name we read FORGED_OIDC_<NAME>_ISSUER /
	// _CLIENT_ID / _CLIENT_SECRET / _DISPLAY (env-cased). See LoadOIDCProviders.
	OIDCProviders []string

	// SAML providers — comma-separated names in FORGED_SAML_PROVIDERS, e.g.
	// "okta,azure". For each name we read FORGED_SAML_<NAME>_METADATA_URL /
	// _ENTITY_ID / _DISPLAY / _CERT_PATH / _KEY_PATH.
	SAMLProviders []string

	// PublicURL is the externally-visible base URL of this forged instance, e.g.
	// "https://forge.example.com". Used for clone URLs shown to users, password
	// reset / email verification links, and OAuth redirect URIs. Behind a reverse
	// proxy this MUST be set, otherwise links will contain the internal bind
	// address (e.g. http://127.0.0.1:8080) and won't work for teammates.
	// SSHPublicHost is the externally-visible SSH hostname (and optional :port)
	// for `ssh://git@<host>/owner/name.git` clone URLs. Defaults to the host
	// portion of PublicURL with the SSH port appended.
	PublicURL     string
	SSHPublicHost string

	// Round 24: storage durability knobs.
	TrashRetainDays    int      // soft-delete grace period (default 30)
	LogRetainDays      int      // CI job log retention (default 30)
	ArtifactRetainDays int      // CI artifact retention (default 30)
	CacheRetainDays    int      // unused CI cache retention (default 7)
	BackupTargets      []string // "rsync:user@host:/path" or "s3:bucket/prefix"
	S3Bucket           string
	S3Prefix           string
	S3Endpoint         string

	// Round 25: enterprise hardening
	BackupPassphrase string // FORGED_BACKUP_PASSPHRASE — empty = no encryption
}

func Default() *Config {
	return &Config{
		DataDir:             ".",
		HTTPAddr:            ":8080",
		SSHAddr:             ":2222",
		CIDocker:            true,
		CIWorkers:           2,
		OSVRescanInterval:   6 * time.Hour,
		RateLimitRPS:        30,
		RateLimitBurst:      60,
		BackupScheduleHours: 24,
		BackupRetainCount:   7,
		BackupPostgresDump:  true,
	}
}

func FromEnv() *Config {
	c := Default()
	if v := os.Getenv("FORGED_DATA_DIR"); v != "" {
		c.DataDir = v
	}
	c.DBDriver = strings.ToLower(strings.TrimSpace(os.Getenv("FORGED_DB_DRIVER")))
	c.DatabaseURL = strings.TrimSpace(os.Getenv("FORGED_DATABASE_URL"))
	if v := os.Getenv("FORGED_HTTP_ADDR"); v != "" {
		c.HTTPAddr = v
	}
	if v := os.Getenv("FORGED_SSH_ADDR"); v != "" {
		c.SSHAddr = v
	}
	if v := os.Getenv("FORGED_CI_DOCKER"); v == "false" || v == "0" || v == "no" {
		c.CIDocker = false
	}
	switch strings.ToLower(strings.TrimSpace(os.Getenv("FORGED_CI_REQUIRE_EXTERNAL_RUNNER"))) {
	case "1", "true", "yes":
		c.CIRequireExternalRunner = true
	}
	c.CIProtectSecrets = c.CIRequireExternalRunner
	switch strings.ToLower(strings.TrimSpace(os.Getenv("FORGED_CI_PROTECT_SECRETS"))) {
	case "0", "false", "no":
		c.CIProtectSecrets = false
	case "":
	default:
		c.CIProtectSecrets = true
	}
	if v := os.Getenv("FORGED_CI_WORKERS"); v != "" {
		if n, err := strconv.Atoi(v); err == nil && n > 0 {
			c.CIWorkers = n
		}
	}
	c.OSVRescanURL = strings.TrimSpace(os.Getenv("FORGED_OSV_RESCAN_URL"))
	if v := strings.TrimSpace(os.Getenv("FORGED_OSV_RESCAN_INTERVAL")); v != "" {
		if interval, err := time.ParseDuration(v); err == nil && interval > 0 {
			c.OSVRescanInterval = interval
		}
	}
	c.AIBaseURL = os.Getenv("FORGED_AI_BASE_URL")
	c.AIAPIKey = os.Getenv("FORGED_AI_API_KEY")
	c.AIModel = os.Getenv("FORGED_AI_MODEL")

	c.SMTPHost = os.Getenv("FORGED_SMTP_HOST")
	if v := os.Getenv("FORGED_SMTP_PORT"); v != "" {
		if n, err := strconv.Atoi(v); err == nil && n > 0 && n <= 65535 {
			c.SMTPPort = n
		}
	}
	if c.SMTPPort == 0 {
		c.SMTPPort = 587
	}
	c.SMTPUsername = os.Getenv("FORGED_SMTP_USERNAME")
	c.SMTPPassword = os.Getenv("FORGED_SMTP_PASSWORD")
	c.SMTPFrom = os.Getenv("FORGED_SMTP_FROM")
	if v := os.Getenv("FORGED_SMTP_TLS"); v == "true" || v == "1" {
		c.SMTPUseTLS = true
	}

	// ParseFloat happily accepts "NaN" / "Inf"; a NaN limit slips past the
	// HTTP layer's `<= 0` fallback and breaks rate limiting, so only accept
	// positive finite values.
	if v := os.Getenv("FORGED_RATE_LIMIT_RPS"); v != "" {
		if f, err := strconv.ParseFloat(v, 64); err == nil && validRate(f) {
			c.RateLimitRPS = f
		}
	}
	if v := os.Getenv("FORGED_RATE_LIMIT_BURST"); v != "" {
		if f, err := strconv.ParseFloat(v, 64); err == nil && validRate(f) {
			c.RateLimitBurst = f
		}
	}
	if v := os.Getenv("FORGED_BACKUP_SCHEDULE_HOURS"); v != "" {
		if n, err := strconv.Atoi(v); err == nil && n >= 0 {
			c.BackupScheduleHours = n
		}
	}
	if v := os.Getenv("FORGED_BACKUP_RETAIN"); v != "" {
		if n, err := strconv.Atoi(v); err == nil && n >= 0 {
			c.BackupRetainCount = n
		}
	}
	// LDAP
	c.LDAPURL = os.Getenv("FORGED_LDAP_URL")
	c.LDAPBindDN = os.Getenv("FORGED_LDAP_BIND_DN")
	c.LDAPBindPassword = os.Getenv("FORGED_LDAP_BIND_PASSWORD")
	c.LDAPUserSearchBase = os.Getenv("FORGED_LDAP_USER_SEARCH_BASE")
	c.LDAPUserFilter = os.Getenv("FORGED_LDAP_USER_FILTER")
	c.LDAPEmailAttr = os.Getenv("FORGED_LDAP_EMAIL_ATTR")
	c.LDAPNameAttr = os.Getenv("FORGED_LDAP_NAME_ATTR")
	c.LDAPUsernameAttr = os.Getenv("FORGED_LDAP_USERNAME_ATTR")
	if v := os.Getenv("FORGED_LDAP_STARTTLS"); v == "true" || v == "1" {
		c.LDAPStartTLS = true
	}
	if v := os.Getenv("FORGED_LDAP_INSECURE_TLS"); v == "true" || v == "1" {
		c.LDAPInsecureSkipTLSVerify = true
	}
	c.LDAPCAFile = strings.TrimSpace(os.Getenv("FORGED_LDAP_CA_FILE"))
	// External URL the platform is reachable at. Optional — when unset we fall
	// back to X-Forwarded-* headers and finally r.Host. See publicURL() in http.
	c.PublicURL = strings.TrimSpace(os.Getenv("FORGED_PUBLIC_URL"))
	c.SSHPublicHost = strings.TrimSpace(os.Getenv("FORGED_SSH_PUBLIC_HOST"))
	if origins := strings.TrimSpace(os.Getenv("FORGED_PUSH_MIRROR_ORIGINS")); origins != "" {
		c.PushMirrorOrigins = strings.Split(origins, ",")
	}
	for _, value := range strings.Split(os.Getenv("FORGED_TRUSTED_PROXY_CIDRS"), ",") {
		if prefix := strings.TrimSpace(value); prefix != "" {
			c.TrustedProxyCIDRs = append(c.TrustedProxyCIDRs, prefix)
		}
	}
	if v := os.Getenv("FORGED_TRASH_RETAIN_DAYS"); v != "" {
		if n, err := strconv.Atoi(v); err == nil && n >= 0 {
			c.TrashRetainDays = n
		}
	}
	if v := os.Getenv("FORGED_LOG_RETAIN_DAYS"); v != "" {
		if n, err := strconv.Atoi(v); err == nil && n >= 0 {
			c.LogRetainDays = n
		}
	}
	if v := os.Getenv("FORGED_ARTIFACT_RETAIN_DAYS"); v != "" {
		if n, err := strconv.Atoi(v); err == nil && n >= 0 {
			c.ArtifactRetainDays = n
		}
	}
	if v := os.Getenv("FORGED_CACHE_RETAIN_DAYS"); v != "" {
		if n, err := strconv.Atoi(v); err == nil && n > 0 {
			c.CacheRetainDays = n
		}
	}
	if v := os.Getenv("FORGED_BACKUP_TARGETS"); v != "" {
		for _, t := range strings.Split(v, ",") {
			t = strings.TrimSpace(t)
			if t != "" {
				c.BackupTargets = append(c.BackupTargets, t)
			}
		}
	}
	c.BackupPassphrase = os.Getenv("FORGED_BACKUP_PASSPHRASE")
	c.S3Bucket = strings.TrimSpace(os.Getenv("FORGED_S3_BUCKET"))
	c.S3Prefix = strings.TrimSpace(os.Getenv("FORGED_S3_PREFIX"))
	c.S3Endpoint = strings.TrimSpace(os.Getenv("FORGED_S3_ENDPOINT"))
	if value := strings.TrimSpace(os.Getenv("FORGED_BACKUP_POSTGRES_DUMP")); value != "" {
		if enabled, err := strconv.ParseBool(value); err == nil {
			c.BackupPostgresDump = enabled
		}
	}
	// OIDC providers list.
	if v := os.Getenv("FORGED_OIDC_PROVIDERS"); v != "" {
		for _, name := range strings.Split(v, ",") {
			name = strings.TrimSpace(name)
			if name != "" {
				c.OIDCProviders = append(c.OIDCProviders, name)
			}
		}
	}
	// SAML providers list.
	if v := os.Getenv("FORGED_SAML_PROVIDERS"); v != "" {
		for _, name := range strings.Split(v, ",") {
			name = strings.TrimSpace(name)
			if name != "" {
				c.SAMLProviders = append(c.SAMLProviders, name)
			}
		}
	}
	return c
}

func validRate(f float64) bool {
	return f > 0 && !math.IsNaN(f) && !math.IsInf(f, 0)
}

// Validate reports configuration that would make the server misbehave at
// runtime (unparseable listen addresses, out-of-range ports, malformed public
// URL, unknown backup target schemes). All problems are joined into one error
// so an operator sees every mistake in a single run.
func (c *Config) Validate() error {
	var errs []error
	if strings.TrimSpace(c.DataDir) == "" {
		errs = append(errs, errors.New("data dir must not be empty"))
	}
	for _, a := range []struct{ name, addr string }{{"http addr", c.HTTPAddr}, {"ssh addr", c.SSHAddr}} {
		if err := validListenAddr(a.addr); err != nil {
			errs = append(errs, fmt.Errorf("%s %q: %w", a.name, a.addr, err))
		}
	}
	if c.CIWorkers < 1 {
		errs = append(errs, fmt.Errorf("ci workers must be >= 1, got %d", c.CIWorkers))
	}
	if _, err := c.DBDSN(); err != nil {
		errs = append(errs, err)
	}
	if c.SMTPHost != "" && (c.SMTPPort < 1 || c.SMTPPort > 65535) {
		errs = append(errs, fmt.Errorf("smtp port out of range: %d", c.SMTPPort))
	}
	if !validRate(c.RateLimitRPS) {
		errs = append(errs, fmt.Errorf("rate limit rps must be a positive finite number, got %v", c.RateLimitRPS))
	}
	if !validRate(c.RateLimitBurst) {
		errs = append(errs, fmt.Errorf("rate limit burst must be a positive finite number, got %v", c.RateLimitBurst))
	}
	for _, prefix := range c.TrustedProxyCIDRs {
		if _, err := netip.ParsePrefix(prefix); err != nil {
			errs = append(errs, fmt.Errorf("FORGED_TRUSTED_PROXY_CIDRS: %w", err))
		}
	}
	if c.BackupScheduleHours < 0 || c.BackupRetainCount < 0 ||
		c.TrashRetainDays < 0 || c.LogRetainDays < 0 || c.ArtifactRetainDays < 0 || c.CacheRetainDays < 0 {
		errs = append(errs, errors.New("backup/retention values must not be negative"))
	}
	if c.PublicURL != "" {
		u, err := url.Parse(c.PublicURL)
		if err != nil || (u.Scheme != "http" && u.Scheme != "https") || u.Host == "" {
			errs = append(errs, fmt.Errorf("public url %q must be an absolute http(s) URL", c.PublicURL))
		}
	}
	if c.LDAPCAFile != "" {
		if _, err := c.LDAPRootCAs(); err != nil {
			errs = append(errs, err)
		}
	}
	for _, t := range c.BackupTargets {
		rest, ok := strings.CutPrefix(t, "rsync:")
		if !ok {
			rest, ok = strings.CutPrefix(t, "s3:")
		}
		// A leading "-" would be parsed by rsync / aws as an option.
		if !ok || rest == "" || strings.HasPrefix(rest, "-") {
			errs = append(errs, fmt.Errorf("backup target %q: expected rsync:<dest> or s3:<bucket/prefix>", t))
		}
	}
	return errors.Join(errs...)
}

// LDAPRootCAs loads LDAPCAFile into a cert pool for ldap.Config.RootCAs.
// Returns (nil, nil) when no CA file is configured, meaning "use the system
// pool". A configured file that is unreadable or contains no PEM
// certificates is an error rather than a silent fallback, so a typo can't
// quietly downgrade verification to the system roots.
func (c *Config) LDAPRootCAs() (*x509.CertPool, error) {
	if c.LDAPCAFile == "" {
		return nil, nil
	}
	data, err := os.ReadFile(c.LDAPCAFile)
	if err != nil {
		return nil, fmt.Errorf("ldap ca file %q: %w", c.LDAPCAFile, err)
	}
	pool := x509.NewCertPool()
	if !pool.AppendCertsFromPEM(data) {
		return nil, fmt.Errorf("ldap ca file %q: no PEM certificates found", c.LDAPCAFile)
	}
	return pool, nil
}

func validListenAddr(addr string) error {
	_, port, err := net.SplitHostPort(addr)
	if err != nil {
		return err
	}
	if n, err := strconv.Atoi(port); err != nil || n < 0 || n > 65535 {
		return fmt.Errorf("invalid port %q", port)
	}
	return nil
}

// OIDCProviderEnv reads the per-provider env vars for one OIDC provider.
// Returns issuer/clientID/clientSecret/displayName.
func (c *Config) OIDCProviderEnv(name string) (issuer, clientID, clientSecret, displayName string) {
	upper := strings.ToUpper(strings.ReplaceAll(name, "-", "_"))
	prefix := "FORGED_OIDC_" + upper + "_"
	return os.Getenv(prefix + "ISSUER"),
		os.Getenv(prefix + "CLIENT_ID"),
		os.Getenv(prefix + "CLIENT_SECRET"),
		os.Getenv(prefix + "DISPLAY")
}

// SAMLProviderEnv reads the per-provider env vars for one SAML provider.
// Returns metadata URL / metadata XML / entity ID / display / cert path / key path.
func (c *Config) SAMLProviderEnv(name string) (metadataURL, metadataXML, entityID, displayName, certPath, keyPath string) {
	upper := strings.ToUpper(strings.ReplaceAll(name, "-", "_"))
	prefix := "FORGED_SAML_" + upper + "_"
	return os.Getenv(prefix + "METADATA_URL"),
		os.Getenv(prefix + "METADATA_XML"),
		os.Getenv(prefix + "ENTITY_ID"),
		os.Getenv(prefix + "DISPLAY"),
		os.Getenv(prefix + "CERT_PATH"),
		os.Getenv(prefix + "KEY_PATH")
}

func (c *Config) DBPath() string { return filepath.Join(c.DataDir, "forged.db") }

// UsesPostgres reports whether the configured backend is Postgres.
func (c *Config) UsesPostgres() bool {
	switch c.DBDriver {
	case "postgres", "postgresql", "pg":
		return true
	case "":
		return isPostgresURL(c.DatabaseURL)
	}
	return false
}

// DBDSN returns what store.Open expects: the SQLite file path by default, or
// the Postgres URL when the Postgres backend is selected.
func (c *Config) DBDSN() (string, error) {
	switch c.DBDriver {
	case "", "sqlite", "sqlite3", "postgres", "postgresql", "pg":
	default:
		return "", fmt.Errorf("FORGED_DB_DRIVER=%q: must be sqlite or postgres", c.DBDriver)
	}
	if !c.UsesPostgres() {
		return c.DBPath(), nil
	}
	return c.PostgresDSN()
}

// PostgresDSN selects a writable PostgreSQL server by default. The CLI's
// migration target uses this even when the running instance uses SQLite.
func (c *Config) PostgresDSN() (string, error) {
	if !isPostgresURL(c.DatabaseURL) {
		return "", errors.New("FORGED_DB_DRIVER=postgres requires FORGED_DATABASE_URL=postgres://user:pass@host:5432/db")
	}
	u, err := url.Parse(c.DatabaseURL)
	if err != nil {
		return "", errors.New("invalid FORGED_DATABASE_URL")
	}
	params, err := url.ParseQuery(u.RawQuery)
	if err != nil {
		return "", errors.New("invalid FORGED_DATABASE_URL parameters")
	}
	if params.Has("target_session_attrs") {
		return c.DatabaseURL, nil
	}
	attrs := strings.TrimSpace(os.Getenv("PGTARGETSESSIONATTRS"))
	if attrs == "" {
		attrs = "read-write"
	}
	if u.RawQuery != "" {
		u.RawQuery += "&"
	}
	u.RawQuery += "target_session_attrs=" + url.QueryEscape(attrs)
	return u.String(), nil
}

func isPostgresURL(s string) bool {
	l := strings.ToLower(s)
	return strings.HasPrefix(l, "postgres://") || strings.HasPrefix(l, "postgresql://")
}
func (c *Config) ReposDir() string          { return filepath.Join(c.DataDir, "repos") }
func (c *Config) HostKeyPath() string       { return filepath.Join(c.DataDir, "ssh_host_ed25519") }
func (c *Config) CIWorkDir() string         { return filepath.Join(c.DataDir, "ci-cache") }
func (c *Config) ArtifactsDir() string      { return filepath.Join(c.DataDir, "artifacts") }
func (c *Config) ReleaseAssetsDir() string  { return filepath.Join(c.DataDir, "release-assets") }
func (c *Config) BackupsDir() string        { return filepath.Join(c.DataDir, "backups") }
func (c *Config) InternalTokenPath() string { return filepath.Join(c.DataDir, ".internal_token") }

// LoadOrCreateInternalToken returns the secret used between the forged process
// and its own git pre-receive hook scripts. Generated lazily on first call.
func (c *Config) LoadOrCreateInternalToken() (string, error) {
	p := c.InternalTokenPath()
	if data, err := os.ReadFile(p); err == nil {
		s := strings.TrimSpace(string(data))
		if len(s) >= 32 {
			// The token authorizes the pre-receive hook endpoint; never leave
			// it group/world readable even if an older build created it so.
			_ = os.Chmod(p, 0o600)
			return s, nil
		}
	}
	buf := make([]byte, 32)
	if _, err := rand.Read(buf); err != nil {
		return "", errors.New("rand: " + err.Error())
	}
	tok := hex.EncodeToString(buf)
	if err := os.WriteFile(p, []byte(tok+"\n"), 0o600); err != nil {
		return "", err
	}
	// WriteFile keeps the mode of a pre-existing file; force 0600.
	if err := os.Chmod(p, 0o600); err != nil {
		return "", err
	}
	return tok, nil
}

func (c *Config) EnsureDirs() error {
	for _, d := range []string{c.DataDir, c.ReposDir(), c.CIWorkDir(), c.ArtifactsDir(), c.ReleaseAssetsDir(), c.BackupsDir()} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			return err
		}
	}
	return nil
}
