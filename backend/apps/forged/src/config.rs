use std::{
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use forged_git::RepositoryLayout;
use ipnet::IpNet;
use rustls::{
    RootCertStore,
    pki_types::{CertificateDer, pem::PemObject},
};
use tempfile::NamedTempFile;
use url::{Url, form_urlencoded};
use zeroize::Zeroizing;

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

const INTERNAL_TOKEN_MAX_BYTES: u64 = 4096;

#[derive(Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub repository_layout: String,
    pub http_addr: String,
    pub http_backlog: u32,
    pub http_tcp_user_timeout: Duration,
    pub ssh_addr: String,
    pub ci_docker: bool,
    pub ci_require_external_runner: bool,
    pub ci_local_runner_dir: Option<PathBuf>,
    pub ci_local_job_api_url: String,
    pub ci_protect_secrets: bool,
    pub ci_workers: i64,
    pub pr_plan_concurrency: usize,
    pub git_spool_mib: usize,
    pub lfs_spool_mib: usize,
    pub osv_rescan_url: String,
    pub osv_rescan_interval: Duration,
    pub db_driver: String,
    pub database_url: String,
    pub ai_base_url: String,
    pub ai_api_key: String,
    pub ai_model: String,
    pub ai_embedding_model: String,
    pub ai_auto_review_prs: bool,
    pub ai_auto_diagnose_failures: bool,
    pub smtp_host: String,
    pub smtp_port: i64,
    pub smtp_username: String,
    pub smtp_password: String,
    pub smtp_from: String,
    pub smtp_use_tls: bool,
    pub rate_limit_rps: f64,
    pub rate_limit_burst: f64,
    pub disable_rate_limit: bool,
    pub telemetry: OpenTelemetryConfig,
    pub trusted_proxy_cidrs: Vec<String>,
    pub push_mirror_origins: Vec<String>,
    pub git_merge_drivers: String,
    pub webhook_public_only: bool,
    pub backup_schedule_hours: i64,
    pub backup_retain_count: i64,
    pub backup_postgres_dump: bool,
    pub ldap_url: String,
    pub ldap_bind_dn: String,
    pub ldap_bind_password: String,
    pub ldap_user_search_base: String,
    pub ldap_user_filter: String,
    pub ldap_email_attr: String,
    pub ldap_name_attr: String,
    pub ldap_username_attr: String,
    pub ldap_start_tls: bool,
    pub ldap_insecure_skip_tls_verify: bool,
    pub ldap_ca_file: String,
    pub oidc_providers: Vec<String>,
    pub saml_providers: Vec<String>,
    pub public_url: String,
    pub ssh_public_host: String,
    pub trash_retain_days: i64,
    pub log_retain_days: i64,
    pub artifact_retain_days: i64,
    pub cache_retain_days: i64,
    pub backup_targets: Vec<String>,
    pub backup_passphrase: String,
    pub s3_bucket: String,
    pub s3_prefix: String,
    pub pages_domains: String,
    pub s3_endpoint: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            data_dir: ".".into(),
            repository_layout: String::new(),
            http_addr: ":8080".into(),
            http_backlog: 1024,
            http_tcp_user_timeout: Duration::from_secs(120),
            ssh_addr: ":2222".into(),
            ci_docker: true,
            ci_require_external_runner: false,
            ci_local_runner_dir: None,
            ci_local_job_api_url: String::new(),
            ci_protect_secrets: false,
            ci_workers: 2,
            pr_plan_concurrency: 16,
            git_spool_mib: 512,
            lfs_spool_mib: 10240,
            osv_rescan_url: String::new(),
            osv_rescan_interval: Duration::from_secs(6 * 60 * 60),
            db_driver: String::new(),
            database_url: String::new(),
            ai_base_url: String::new(),
            ai_api_key: String::new(),
            ai_model: String::new(),
            ai_embedding_model: String::new(),
            ai_auto_review_prs: false,
            ai_auto_diagnose_failures: false,
            smtp_host: String::new(),
            smtp_port: 0,
            smtp_username: String::new(),
            smtp_password: String::new(),
            smtp_from: String::new(),
            smtp_use_tls: false,
            rate_limit_rps: 30.0,
            rate_limit_burst: 60.0,
            disable_rate_limit: false,
            telemetry: OpenTelemetryConfig::default(),
            trusted_proxy_cidrs: Vec::new(),
            push_mirror_origins: Vec::new(),
            git_merge_drivers: String::new(),
            webhook_public_only: false,
            backup_schedule_hours: 24,
            backup_retain_count: 7,
            backup_postgres_dump: true,
            ldap_url: String::new(),
            ldap_bind_dn: String::new(),
            ldap_bind_password: String::new(),
            ldap_user_search_base: String::new(),
            ldap_user_filter: String::new(),
            ldap_email_attr: String::new(),
            ldap_name_attr: String::new(),
            ldap_username_attr: String::new(),
            ldap_start_tls: false,
            ldap_insecure_skip_tls_verify: false,
            ldap_ca_file: String::new(),
            oidc_providers: Vec::new(),
            saml_providers: Vec::new(),
            public_url: String::new(),
            ssh_public_host: String::new(),
            trash_retain_days: 0,
            log_retain_days: 0,
            artifact_retain_days: 0,
            cache_retain_days: 0,
            backup_targets: Vec::new(),
            backup_passphrase: String::new(),
            s3_bucket: String::new(),
            s3_prefix: String::new(),
            pages_domains: String::new(),
            s3_endpoint: String::new(),
        }
    }
}

#[derive(Clone)]
pub struct OpenTelemetryConfig {
    pub exporter: String,
    pub endpoint: String,
    pub headers: String,
    pub sample: f64,
}

impl Default for OpenTelemetryConfig {
    fn default() -> Self {
        Self {
            exporter: String::new(),
            endpoint: String::new(),
            headers: String::new(),
            sample: 1.0,
        }
    }
}

impl OpenTelemetryConfig {
    fn from_env() -> Self {
        Self {
            exporter: trimmed_env("OTEL_EXPORTER").to_ascii_lowercase(),
            endpoint: trimmed_env("OTEL_ENDPOINT"),
            headers: forged_env("OTEL_HEADERS"),
            sample: trimmed_env("OTEL_SAMPLE")
                .parse::<f64>()
                .ok()
                .filter(|sample| (0.0..=1.0).contains(sample))
                .unwrap_or(Self::default().sample),
        }
    }
}

pub struct OidcProviderEnv {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub display_name: String,
}

pub struct SamlProviderEnv {
    pub metadata_url: String,
    pub metadata_xml: String,
    pub entity_id: String,
    pub display_name: String,
    pub cert_path: String,
    pub key_path: String,
}

impl Config {
    pub fn use_default_runner_for_application(&mut self) {
        if self.ci_local_runner_dir.is_none() {
            self.ci_require_external_runner = true;
            self.ci_protect_secrets = ci_secret_protection(true);
        }
    }

    pub fn new_repository_layout(&self, default: RepositoryLayout) -> Result<RepositoryLayout> {
        match self.repository_layout.as_str() {
            "" => Ok(default),
            "id" => Ok(RepositoryLayout::Id),
            "namespace" => Ok(RepositoryLayout::Slug),
            _ => bail!("FORGED_REPOSITORY_LAYOUT must be id or namespace"),
        }
    }

    pub fn from_env() -> Self {
        let defaults = Self::default();
        let ci_require_external_runner = matches!(
            forged_env("CI_REQUIRE_EXTERNAL_RUNNER")
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "1" | "true" | "yes"
        );
        let ci_protect_secrets = ci_secret_protection(ci_require_external_runner);
        let push_mirror_origins = trimmed_env("PUSH_MIRROR_ORIGINS");

        Self {
            data_dir: env::var_os("FORGED_DATA_DIR")
                .filter(|value| !value.is_empty())
                .map_or(defaults.data_dir, PathBuf::from),
            repository_layout: trimmed_env("REPOSITORY_LAYOUT"),
            http_addr: nonempty_env("HTTP_ADDR").unwrap_or(defaults.http_addr),
            http_backlog: integer_env("HTTP_BACKLOG", 1, 65_535)
                .map_or(defaults.http_backlog, |value| value as u32),
            http_tcp_user_timeout: integer_env("HTTP_TCP_USER_TIMEOUT_SECONDS", 1, 3600)
                .map_or(defaults.http_tcp_user_timeout, |value| {
                    Duration::from_secs(value as u64)
                }),
            ssh_addr: nonempty_env("SSH_ADDR").unwrap_or(defaults.ssh_addr),
            ci_docker: !matches!(forged_env("CI_DOCKER").as_str(), "false" | "0" | "no"),
            ci_require_external_runner,
            ci_local_runner_dir: env::var_os("FORGED_CI_LOCAL_RUNNER_DIR")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from),
            ci_local_job_api_url: forged_env("CI_LOCAL_JOB_API_URL"),
            ci_protect_secrets,
            ci_workers: integer_env("CI_WORKERS", 1, i64::MAX).unwrap_or(defaults.ci_workers),
            git_spool_mib: nonempty_env("GIT_SPOOL_MIB").map_or(defaults.git_spool_mib, |value| {
                value.parse().unwrap_or(usize::MAX)
            }),
            lfs_spool_mib: nonempty_env("LFS_SPOOL_MIB").map_or(defaults.lfs_spool_mib, |value| {
                value.parse().unwrap_or_default()
            }),
            pr_plan_concurrency: nonempty_env("PR_PLAN_CONCURRENCY")
                .map_or(defaults.pr_plan_concurrency, |value| {
                    value.parse().unwrap_or_default()
                }),
            osv_rescan_url: trimmed_env("OSV_RESCAN_URL"),
            osv_rescan_interval: trimmed_env("OSV_RESCAN_INTERVAL")
                .parse::<jiff::SignedDuration>()
                .ok()
                .and_then(|duration| Duration::try_from(duration).ok())
                .filter(|duration| !duration.is_zero())
                .unwrap_or(defaults.osv_rescan_interval),
            db_driver: trimmed_env("DB_DRIVER").to_lowercase(),
            database_url: trimmed_env("DATABASE_URL"),
            ai_base_url: forged_env("AI_BASE_URL"),
            ai_api_key: forged_env("AI_API_KEY"),
            ai_model: forged_env("AI_MODEL"),
            ai_embedding_model: forged_env("AI_EMBEDDING_MODEL"),
            ai_auto_review_prs: ai_flag("AI_AUTO_REVIEW_PRS"),
            ai_auto_diagnose_failures: ai_flag("AI_AUTO_DIAGNOSE_FAILURES"),
            smtp_host: forged_env("SMTP_HOST"),
            smtp_port: integer_env("SMTP_PORT", 1, 65_535).unwrap_or(587),
            smtp_username: forged_env("SMTP_USERNAME"),
            smtp_password: forged_env("SMTP_PASSWORD"),
            smtp_from: forged_env("SMTP_FROM"),
            smtp_use_tls: true_env("SMTP_TLS"),
            rate_limit_rps: rate_env("RATE_LIMIT_RPS").unwrap_or(defaults.rate_limit_rps),
            rate_limit_burst: rate_env("RATE_LIMIT_BURST").unwrap_or(defaults.rate_limit_burst),
            disable_rate_limit: matches!(
                trimmed_env("DISABLE_RATE_LIMIT")
                    .to_ascii_lowercase()
                    .as_str(),
                "1" | "true" | "yes"
            ),
            telemetry: OpenTelemetryConfig::from_env(),
            trusted_proxy_cidrs: list_env("TRUSTED_PROXY_CIDRS"),
            push_mirror_origins: if push_mirror_origins.is_empty() {
                Vec::new()
            } else {
                push_mirror_origins.split(',').map(str::to_owned).collect()
            },
            git_merge_drivers: forged_env("GIT_MERGE_DRIVERS"),
            webhook_public_only: true_env("WEBHOOK_PUBLIC_ONLY"),
            backup_schedule_hours: integer_env("BACKUP_SCHEDULE_HOURS", 0, i64::MAX)
                .unwrap_or(defaults.backup_schedule_hours),
            backup_retain_count: integer_env("BACKUP_RETAIN", 0, i64::MAX)
                .unwrap_or(defaults.backup_retain_count),
            backup_postgres_dump: match trimmed_env("BACKUP_POSTGRES_DUMP").as_str() {
                "1" | "t" | "T" | "true" | "True" | "TRUE" => true,
                "0" | "f" | "F" | "false" | "False" | "FALSE" => false,
                _ => defaults.backup_postgres_dump,
            },
            ldap_url: forged_env("LDAP_URL"),
            ldap_bind_dn: forged_env("LDAP_BIND_DN"),
            ldap_bind_password: forged_env("LDAP_BIND_PASSWORD"),
            ldap_user_search_base: forged_env("LDAP_USER_SEARCH_BASE"),
            ldap_user_filter: forged_env("LDAP_USER_FILTER"),
            ldap_email_attr: forged_env("LDAP_EMAIL_ATTR"),
            ldap_name_attr: forged_env("LDAP_NAME_ATTR"),
            ldap_username_attr: forged_env("LDAP_USERNAME_ATTR"),
            ldap_start_tls: true_env("LDAP_STARTTLS"),
            ldap_insecure_skip_tls_verify: true_env("LDAP_INSECURE_TLS"),
            ldap_ca_file: trimmed_env("LDAP_CA_FILE"),
            oidc_providers: list_env("OIDC_PROVIDERS"),
            saml_providers: list_env("SAML_PROVIDERS"),
            public_url: trimmed_env("PUBLIC_URL"),
            ssh_public_host: trimmed_env("SSH_PUBLIC_HOST"),
            trash_retain_days: integer_env("TRASH_RETAIN_DAYS", 0, i64::MAX).unwrap_or_default(),
            log_retain_days: integer_env("LOG_RETAIN_DAYS", 0, i64::MAX).unwrap_or_default(),
            artifact_retain_days: integer_env("ARTIFACT_RETAIN_DAYS", 0, i64::MAX)
                .unwrap_or_default(),
            cache_retain_days: integer_env("CACHE_RETAIN_DAYS", 1, i64::MAX).unwrap_or_default(),
            backup_targets: list_env("BACKUP_TARGETS"),
            backup_passphrase: forged_env("BACKUP_PASSPHRASE"),
            s3_bucket: trimmed_env("S3_BUCKET"),
            s3_prefix: trimmed_env("S3_PREFIX"),
            pages_domains: trimmed_env("PAGES_DOMAINS"),
            s3_endpoint: trimmed_env("S3_ENDPOINT"),
        }
    }

    /// Report all configuration errors together so they can be corrected in one pass.
    pub fn validate(&self) -> Result<()> {
        let mut errors = Vec::new();
        if self.data_dir.to_string_lossy().trim().is_empty() {
            errors.push("data dir must not be empty".into());
        }
        for (name, addr) in [("http addr", &self.http_addr), ("ssh addr", &self.ssh_addr)] {
            if let Err(error) = listen_parts(addr) {
                errors.push(format!("{name} {addr:?}: {error}"));
            }
        }
        if self.git_spool_mib > 65536 {
            errors.push("FORGED_GIT_SPOOL_MIB must be in 0..=65536".to_owned());
        }
        if !(1..=1048576).contains(&self.lfs_spool_mib) {
            errors.push("FORGED_LFS_SPOOL_MIB must be in 1..=1048576".to_owned());
        }
        if !(1..=128).contains(&self.pr_plan_concurrency) {
            errors.push("PR plan concurrency must be in 1..=128".to_owned());
        }
        if self.ci_workers < 1 {
            errors.push(format!("ci workers must be >= 1, got {}", self.ci_workers));
        }
        if let Err(error) = self.db_dsn() {
            errors.push(error.to_string());
        }
        if !self.smtp_host.is_empty() && !(1..=65_535).contains(&self.smtp_port) {
            errors.push(format!("smtp port out of range: {}", self.smtp_port));
        }
        if !valid_rate(self.rate_limit_rps) {
            errors.push(format!(
                "rate limit rps must be a positive finite number, got {}",
                self.rate_limit_rps
            ));
        }
        if !self.rate_limit_burst.is_finite() || self.rate_limit_burst < 1.0 {
            errors.push(format!(
                "rate limit burst must be a finite number of at least 1, got {}",
                self.rate_limit_burst
            ));
        }
        for prefix in &self.trusted_proxy_cidrs {
            if let Err(error) = prefix.parse::<IpNet>() {
                errors.push(format!("FORGED_TRUSTED_PROXY_CIDRS {prefix:?}: {error}"));
            }
        }
        if [
            self.backup_schedule_hours,
            self.backup_retain_count,
            self.trash_retain_days,
            self.log_retain_days,
            self.artifact_retain_days,
            self.cache_retain_days,
        ]
        .into_iter()
        .any(|value| value < 0)
        {
            errors.push("backup/retention values must not be negative".into());
        }
        if !self.public_url.is_empty() && !is_public_url(&self.public_url) {
            errors.push(format!(
                "public url {:?} must be an absolute http(s) URL",
                self.public_url
            ));
        }
        if let Err(error) = self.ldap_root_cas() {
            errors.push(format!("{error:#}"));
        }
        for target in &self.backup_targets {
            let dest = target
                .strip_prefix("rsync:")
                .or_else(|| target.strip_prefix("s3:"));
            if !dest.is_some_and(|value| !value.is_empty() && !value.starts_with('-')) {
                errors.push(format!(
                    "backup target {target:?}: expected rsync:<dest> or s3:<bucket/prefix>"
                ));
            }
        }
        ensure!(errors.is_empty(), "{}", errors.join("\n"));
        Ok(())
    }

    pub fn http_bind_addr(&self) -> Result<String> {
        bind_addr(&self.http_addr)
    }

    pub fn ssh_bind_addr(&self) -> Result<String> {
        bind_addr(&self.ssh_addr)
    }

    pub fn uses_postgres(&self) -> bool {
        match self.db_driver.as_str() {
            "postgres" | "postgresql" | "pg" => true,
            "" => is_postgres_url(&self.database_url),
            _ => false,
        }
    }

    pub fn db_dsn(&self) -> Result<String> {
        match self.db_driver.as_str() {
            "" | "sqlite" | "sqlite3" | "postgres" | "postgresql" | "pg" => {}
            driver => bail!("FORGED_DB_DRIVER={driver:?}: must be sqlite or postgres"),
        }
        if self.uses_postgres() {
            self.postgres_dsn()
        } else {
            Ok(self.db_path().to_string_lossy().into_owned())
        }
    }

    /// Use a writable session by default. This also configures a database
    /// migration target when the current installation still uses SQLite.
    pub fn postgres_dsn(&self) -> Result<String> {
        let dsn = &self.database_url;
        ensure!(
            is_postgres_url(dsn),
            "FORGED_DB_DRIVER=postgres requires FORGED_DATABASE_URL=postgres://user:pass@host:5432/db"
        );

        let (before_fragment, fragment) = dsn
            .split_once('#')
            .map_or((dsn.as_str(), None), |(url, fragment)| {
                (url, Some(fragment))
            });
        let (base, query) = before_fragment
            .split_once('?')
            .unwrap_or((before_fragment, ""));
        ensure!(valid_postgres_base(base), "invalid FORGED_DATABASE_URL");
        ensure!(
            !query.contains(';') && valid_url_characters(query),
            "invalid FORGED_DATABASE_URL parameters"
        );
        ensure!(
            fragment.is_none_or(valid_url_characters),
            "invalid FORGED_DATABASE_URL"
        );
        if form_urlencoded::parse(query.as_bytes()).any(|(name, _)| name == "target_session_attrs")
        {
            return Ok(dsn.clone());
        }

        let attrs = env::var("PGTARGETSESSIONATTRS").unwrap_or_default();
        let attrs = attrs.trim();
        let attrs = if attrs.is_empty() {
            "read-write"
        } else {
            attrs
        };
        let mut query = query.to_owned();
        if !query.is_empty() {
            query.push('&');
        }
        query.push_str(
            &form_urlencoded::Serializer::new(String::new())
                .append_pair("target_session_attrs", attrs)
                .finish(),
        );
        let mut result = format!("{base}?{query}");
        if let Some(fragment) = fragment {
            result.push('#');
            result.push_str(fragment);
        }
        Ok(result)
    }

    /// A configured PEM bundle replaces the system trust store for LDAP.
    pub fn ldap_root_cas(&self) -> Result<Option<RootCertStore>> {
        if self.ldap_ca_file.is_empty() {
            return Ok(None);
        }
        let pem = fs::read(&self.ldap_ca_file)
            .with_context(|| format!("ldap ca file {:?}", self.ldap_ca_file))?;
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(
            CertificateDer::pem_slice_iter(&pem).filter_map(|cert| cert.ok()),
        );
        ensure!(
            !roots.is_empty(),
            "ldap ca file {:?}: no PEM certificates found",
            self.ldap_ca_file
        );
        Ok(Some(roots))
    }

    pub fn oidc_provider_env(&self, name: &str) -> OidcProviderEnv {
        let prefix = format!("OIDC_{}", provider_env_name(name));
        OidcProviderEnv {
            issuer: forged_env(&format!("{prefix}_ISSUER")),
            client_id: forged_env(&format!("{prefix}_CLIENT_ID")),
            client_secret: forged_env(&format!("{prefix}_CLIENT_SECRET")),
            display_name: forged_env(&format!("{prefix}_DISPLAY")),
        }
    }

    pub fn saml_provider_env(&self, name: &str) -> SamlProviderEnv {
        let prefix = format!("SAML_{}", provider_env_name(name));
        SamlProviderEnv {
            metadata_url: forged_env(&format!("{prefix}_METADATA_URL")),
            metadata_xml: forged_env(&format!("{prefix}_METADATA_XML")),
            entity_id: forged_env(&format!("{prefix}_ENTITY_ID")),
            display_name: forged_env(&format!("{prefix}_DISPLAY")),
            cert_path: forged_env(&format!("{prefix}_CERT_PATH")),
            key_path: forged_env(&format!("{prefix}_KEY_PATH")),
        }
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("forged.db")
    }

    pub fn repos_dir(&self) -> PathBuf {
        self.data_dir.join("repos")
    }

    pub fn host_key_path(&self) -> PathBuf {
        self.data_dir.join("ssh_host_ed25519")
    }

    pub fn ci_work_dir(&self) -> PathBuf {
        self.data_dir.join("ci-cache")
    }

    pub fn artifacts_dir(&self) -> PathBuf {
        self.data_dir.join("artifacts")
    }

    pub fn release_assets_dir(&self) -> PathBuf {
        self.data_dir.join("release-assets")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.data_dir.join("backups")
    }

    pub fn internal_token_path(&self) -> PathBuf {
        self.data_dir.join(".internal_token")
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [
            self.data_dir.clone(),
            self.repos_dir(),
            self.ci_work_dir(),
            self.artifacts_dir(),
            self.release_assets_dir(),
            self.backups_dir(),
            self.data_dir.join("registry"),
        ] {
            fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        }
        Ok(())
    }

    /// Prepare the shared key for hooks and existing encrypted data during first setup.
    pub fn provision_internal_token(&self) -> Result<()> {
        let path = self.internal_token_path();
        let directory = &self.data_dir;
        if verify_internal_token(&path)? {
            return Ok(());
        }
        fs::create_dir_all(directory).context("create Forge data directory")?;
        let mut random = Zeroizing::new([0_u8; 32]);
        getrandom::fill(&mut *random).map_err(|error| anyhow!("generate internal key: {error}"))?;
        let token = Zeroizing::new(hex::encode(random.as_slice()));
        let mut temp = NamedTempFile::new_in(directory).context("create temporary internal key")?;
        #[cfg(unix)]
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        writeln!(temp, "{}", &*token).context("write internal key")?;
        temp.as_file().sync_all().context("sync internal key")?;
        match temp.persist_noclobber(&path) {
            Ok(_) => {
                #[cfg(unix)]
                fs::File::open(directory)?
                    .sync_all()
                    .context("sync Forge data directory")?;
                Ok(())
            }
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                ensure!(
                    verify_internal_token(&path)?,
                    "internal key disappeared during setup"
                );
                Ok(())
            }
            Err(error) => Err(error.error).context("publish internal key"),
        }
    }
}

fn verify_internal_token(path: &Path) -> anyhow::Result<bool> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context("open existing internal key"),
    };
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "internal key must be a regular file");
    let mut bytes = Zeroizing::new(Vec::new());
    (&file)
        .take(INTERNAL_TOKEN_MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= INTERNAL_TOKEN_MAX_BYTES
            && std::str::from_utf8(&bytes)?.trim().len() >= 32,
        "invalid existing internal key"
    );
    #[cfg(unix)]
    {
        if metadata.permissions().mode() & 0o777 != 0o600 {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(true)
}

fn forged_env(key: &str) -> String {
    env::var(format!("FORGED_{key}")).unwrap_or_default()
}

fn nonempty_env(key: &str) -> Option<String> {
    let value = forged_env(key);
    (!value.is_empty()).then_some(value)
}

fn trimmed_env(key: &str) -> String {
    forged_env(key).trim().to_owned()
}

fn true_env(key: &str) -> bool {
    matches!(forged_env(key).as_str(), "true" | "1")
}

fn ci_secret_protection(default: bool) -> bool {
    match trimmed_env("CI_PROTECT_SECRETS")
        .to_ascii_lowercase()
        .as_str()
    {
        "0" | "false" | "no" => false,
        "" => default,
        _ => true,
    }
}

fn ai_flag(key: &str) -> bool {
    !matches!(
        trimmed_env(key).to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "no" | "off"
    )
}

fn integer_env(key: &str, min: i64, max: i64) -> Option<i64> {
    forged_env(key)
        .parse()
        .ok()
        .filter(|value| (min..=max).contains(value))
}

fn rate_env(key: &str) -> Option<f64> {
    forged_env(key)
        .parse()
        .ok()
        .filter(|value| valid_rate(*value))
}

fn valid_rate(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

fn list_env(key: &str) -> Vec<String> {
    forged_env(key)
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect()
}

fn provider_env_name(name: &str) -> String {
    name.replace('-', "_").to_uppercase()
}

fn listen_parts(addr: &str) -> Result<(&str, u16)> {
    let (host, port) = addr.rsplit_once(':').context("missing port in address")?;
    let host = if let Some(host) = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
    {
        ensure!(!host.contains(['[', ']']), "invalid brackets in host");
        host
    } else {
        ensure!(
            !host.contains(['[', ']', ':']),
            "invalid host or missing IPv6 brackets"
        );
        host
    };
    let port = port
        .parse::<i32>()
        .ok()
        .and_then(|port| u16::try_from(port).ok())
        .with_context(|| format!("invalid port {port:?}"))?;
    Ok((host, port))
}

fn bind_addr(addr: &str) -> Result<String> {
    let (host, port) = listen_parts(addr)?;
    if host.is_empty() {
        Ok(format!("[::]:{port}"))
    } else if host.contains(':') {
        Ok(format!("[{host}]:{port}"))
    } else {
        Ok(format!("{host}:{port}"))
    }
}

fn is_public_url(value: &str) -> bool {
    let Some((_, rest)) = value.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    valid_url_characters(value)
        && !authority.is_empty()
        && !authority.contains('\\')
        && Url::parse(value)
            .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
}

fn is_postgres_url(value: &str) -> bool {
    value.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("postgres") || scheme.eq_ignore_ascii_case("postgresql")
    })
}

fn valid_postgres_base(value: &str) -> bool {
    if !valid_url_characters(value) {
        return false;
    }
    let Some((_, rest)) = value.split_once("://") else {
        return false;
    };
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (userinfo, hosts) = authority.rsplit_once('@').unwrap_or(("", authority));

    // The PostgreSQL URI permits multiple hosts. Parse each host separately
    // because the generic URL parser supports only one port per authority.
    let valid_userinfo =
        userinfo.is_empty() || Url::parse(&format!("postgres://{userinfo}@localhost/")).is_ok();
    valid_userinfo
        && hosts
            .split(',')
            .all(|host| Url::parse(&format!("postgres://{host}/{path}")).is_ok())
}

fn valid_url_characters(value: &str) -> bool {
    let mut bytes = value.bytes();
    while let Some(byte) = bytes.next() {
        if byte.is_ascii_control() {
            return false;
        }
        if byte == b'%'
            && (!bytes.next().is_some_and(|byte| byte.is_ascii_hexdigit())
                || !bytes.next().is_some_and(|byte| byte.is_ascii_hexdigit()))
        {
            return false;
        }
    }
    true
}
