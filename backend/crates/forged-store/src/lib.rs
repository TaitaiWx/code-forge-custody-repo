mod account_credentials;
mod account_profile;
mod accounts;
mod admin_accounts;
mod ai_context;
mod alerts;
mod artifact_catalog;
mod artifact_retention;
pub use artifact_catalog::{ArtifactFilter, BuildArtifact, ReleaseRequest, VerifiedBuild};
mod audit;
mod audit_delivery;
mod audit_sinks;
mod authentication;
mod backup_mirror;
mod backup_snapshot;
mod browser_reauth;
mod browser_recovery;
mod browser_sessions;
mod browser_setup;
mod browser_totp;
mod catalog;
mod ci_cache_storage;
mod ci_deployments;
mod ci_log_retention;
mod ci_schedules;
mod ci_secrets;
mod code_embeddings;
mod dependency_rescans;
mod discussion_notifications;
mod external_accounts;
mod external_identity_links;
mod github_history;
mod gpg_keys;
mod issues;
pub use issues::work_tracking;
mod ldap_accounts;
mod lfs_locks;
pub use lfs_locks::LfsLock;
mod lfs_read;
mod lfs_write;
mod migrations;
mod notifications;
mod object_migration;
mod oidc_login;
mod org_resources;
mod organizations;
mod packages;
mod passkeys;
mod payloads;
mod pipeline_controls;
mod pipeline_history;
mod pipeline_read;
mod postgres;
mod profiles;
mod pull_request_queue;
mod pull_request_reviews;
mod pull_requests;
mod push_ci;
mod push_effects;
mod push_mirrors;
mod push_policy;
mod push_secrets;
mod queue_scan_gates;
mod release_asset_upload;
mod releases;
mod repository_activity;
mod repository_branch_write;
mod repository_change;
mod repository_ci_cache;
mod repository_collaborators;
mod repository_creation;
mod repository_discovery;
mod repository_fork;
mod repository_imports;
mod repository_index;
mod repository_initialization;
mod repository_maintenance;
mod repository_pages;
mod repository_protections;
mod repository_read;
mod repository_settings;
pub use repository_pages::PagePublication;
mod repository_stars;
mod repository_tag_write;
mod repository_topics;
mod repository_transfer;
mod repository_watches;
mod repository_wiki;
mod runner_artifact;
mod runner_claim;
mod runner_lease;
mod runner_management;
mod runner_scheduler;
mod runner_secrets;
mod saml_state;
mod saved_replies;
mod scan_report_reads;
mod scan_reports;
mod scan_retention;
mod search;
mod secret_history;
mod site_settings;
mod sqlite_import;
mod ssh_keys;
mod sso_login;
mod sso_providers;
mod storage_admin;
mod storage_maintenance;
mod system_observability;
mod totp_settings;
mod trash_purge;
mod webhooks;
mod workflow_cache;

pub use account_credentials::{AccountCredential, PERSONAL_ACCESS_TOKEN_PREFIX, TokenScopes};
pub use accounts::{AccountChange, AccountMutationRejected};
pub use admin_accounts::{
    AdminAccountChange, AdminAccountError, AdminActivityItem, AdminDirectoryUser, AdminNewAccount,
    AdminPage,
};
pub use ai_context::{PipelineDiagnosis, RepositoryExcerpt};
pub use alerts::{
    AlertChange, AlertDelivery, AlertDeliveryPayload, AlertInput, AlertMetrics, AlertRule,
};
pub use artifact_retention::{ArtifactDeletion, ArtifactDeletionState};
pub use audit::{ActivityExportRow, AdminAuditEvent, AuditFilters};
pub use audit_delivery::{AuditDelivery, AuditDeliveryOutcome, AuditDeliveryPayload};
pub use audit_sinks::{AuditDestination, AuditSinkChange, AuditSinkError, AuditSinkPatch};
pub use authentication::{Identity, LocalPassword, VerifiedPassword};
pub use backup_mirror::BackupMirrorAttempt;
pub use backup_snapshot::copy_sqlite_for_backup;
pub use browser_reauth::{BrowserCredentialError, BrowserCredentialProof, CredentialBrowser};
pub use browser_recovery::{BrowserRecovery, BrowserRecoveryMail};
pub use browser_sessions::{BrowserSession, LoginContext, PasswordLogin};
pub use browser_setup::{BrowserPasswordHash, BrowserSetupError, PublicSiteSettings};
pub use browser_totp::{BrowserTotp, PasskeyTotpContext};
pub use catalog::{AuditEvent, Repository, User};
pub use ci_cache_storage::{
    CiCacheEntry, CiCacheUpload, CiCacheUploadError, PendingCacheBlob, ci_cache_blob_key,
};
pub use ci_deployments::{
    CiDeployment, CiEnvironment, CiEnvironmentConfig, CiEnvironmentRow, CiRequestContext,
    NewCiDeployment,
};
pub use ci_schedules::{ScheduleCheckpoint, ScheduledPipeline};
pub use ci_secrets::CiSecretEntry;
pub use code_embeddings::{CodeEmbedding, CodeEmbeddingHit};
pub use dependency_rescans::{
    DEPENDENCY_RESCAN_MAX_FINDINGS, DEPENDENCY_RESCAN_TIMEOUT, DependencyRecheckResult,
    DependencyRescanClaim, DependencyRescanFinding, DependencyRescanPackage,
};
pub use external_identity_links::{
    ExternalIdentity, IdentityLinkApproval, IdentityLinkError, IdentityLinkRequest,
    IdentityLoginMethod, SamlIdentityLinkRequest, SamlLinkClaim,
};
pub use github_history::{GithubHistory, GithubImportError, GithubItem, Record as GithubRecord};
pub use gpg_keys::{AccountGpgKey, NewGpgKey, VerificationKey};
pub use issues::{
    DiscussionKind, DiscussionSummary, Issue, IssueBoard, IssueBoardCardPlacement,
    IssueBoardColumn, IssueBoardDetail, IssueBoardError, IssueChange, IssueComment,
    IssueMetadataError, LabelTarget, NewIssueBoardColumn, ReactionError, ReactionSummary,
    ReactionTarget, ReactionUpdate, RepositoryLabel, RepositoryMilestone,
};
pub use ldap_accounts::LdapIdentityClaim;
pub use lfs_read::LfsObject;
pub use lfs_write::{LfsUploadError, LfsUploadMode, LfsUploadReservation};
pub use migrations::SchemaStatus;
pub use notifications::{
    InboxNotification, MailOutcome, NotificationMail, NotificationPreferences,
};
pub use object_migration::{ObjectCollection, StoredObject, lfs_object_key};
pub use oidc_login::OidcLoginState;
pub use org_resources::{
    CiWorkspaceCapacity, CiWorkspaceLimits, OrganizationResourceError, OrganizationResourceRead,
    OrganizationResourceUpdate, OrganizationUsageHistory, OrganizationUsageStatement, StorageUsage,
};
pub use organizations::{
    GroupApprovals, GroupSecretProtection, OrganizationDetails, OrganizationEditor,
    OrganizationError, OrganizationLookup, OrganizationPermission, OrganizationPolicy,
    OrganizationPolicySettings, OrganizationReader, OrganizationRecord,
};
pub use packages::{
    NpmPackageState, NpmRelease, NpmRevisionChange, OciDependency, OciManifestPublication,
    OciObjectKind, OciReference, OciUploadChange, Package, PackageAccess, PackageSummary,
    PackageVersion, PendingRegistryFile, RegistryBlob, RegistryFile, RegistryManifestRoot,
    RegistryPublishCredential, RegistryPublishError, RegistryResource, RegistryScope,
    RegistryTarget, RegistryToken,
};
pub use passkeys::{
    PasskeyError, PasskeyLogin, PasskeyRegistration, StoredPasskey, VerifiedPasskeyUse,
};
pub use payloads::ArtifactDownload;
pub use pipeline_controls::{PipelineControlError, PipelineRetrySource};
pub use pipeline_history::{PipelineHistoryFilter, PipelineHistoryRow};
pub use pipeline_read::{
    JOB_LOG_BATCH_SIZE, PipelineLogBatch, PipelineLogLine, PipelineRun, PipelineRunJob,
};
pub use profiles::{PublicProfile, PublicProfileUser};
pub use pull_request_queue::{
    CodeownerAssignment, CodeownerRequirements, DirectMergePlan, DirectMergePolicy,
    DirectMergeReservation, MergeQueueEntry, MergeQueueError, MergeQueueSetting, MergeQueueWork,
    MergeReviewProtection, MergeStorageAdmission, OrganizationApprovals, QueueMergeCandidate,
    QueuePublication, QueueTerminal, QueueValidationPlan,
};
pub use pull_request_reviews::{
    PullRequestReviewError, ReviewChange, ReviewChangeResult, ReviewComment, ReviewCommentInput,
    ReviewHead, ReviewSuggestion, ReviewSuggestionError, ReviewVerdict, SuggestionPublication,
    SuggestionReservation,
};
pub use pull_requests::{
    ArmedPullRequest, AutoMergeArmOutcome, AutoMergeSettings, CrossForkChange, CrossForkError,
    CrossForkReservation, CrossForkSnapshot, NewPullRequest, PullRequest, PullRequestAutoMerge,
    PullRequestChange, PullRequestComment, PullRequestCreation, PullRequestError,
    PullRequestWorkflows,
};
pub use push_ci::{
    PendingPushJob, PendingPushWorkflow, PushWorkflowEvent, PushWorkflowTrigger, WorkflowPlan,
};
pub use push_effects::{PushRefEffect, RecordedMergeEffect};
pub use push_mirrors::{
    PushMirror, PushMirrorConfig, PushMirrorError, PushMirrorSource, PushMirrorView, PushMirrorWork,
};
pub use push_policy::{
    PushPolicyRepository, PushRefPolicy, branch_pattern_matches, valid_branch_pattern,
};
pub use push_secrets::SecretProtectionMode;
pub use queue_scan_gates::{QueueScanDecision, QueueScanInput};
pub use release_asset_upload::{
    NewReleaseAsset, ReleaseAsset, ReleaseAssetAbandon, ReleaseAssetReservation,
    ReleaseAssetUploadError, valid_release_asset_name,
};
pub use releases::{Release, ReleaseMutationError, ReleaseNotes};
pub use repository_activity::{GlobalActivity, RepositoryActivity};
pub use repository_branch_write::{BranchWriteError, BranchWritePolicy, BranchWriteReservation};
pub use repository_ci_cache::{RepositoryCacheError, RepositoryCacheReservation};
pub use repository_collaborators::{CollaboratorChangeError, RepositoryCollaborator};
pub use repository_creation::{NewRepository, PendingRepository, RepositoryCreationError};
pub use repository_discovery::DiscoveredRepository;
pub use repository_fork::{ForkSourceOption, RepositoryForkError};
pub use repository_imports::{
    ImportAdmission, ImportBatch, ImportDestination, ImportPreview, ImportedRepository,
    RepositoryImport,
};
pub use repository_index::{
    Contributor, ContributorSnapshot, IndexFile, RepositoryIndex, RepositoryLicense,
    RepositoryMetadata,
};
pub use repository_initialization::InitialBranchEffect;
pub use repository_protections::{
    BranchProtectionRule, BranchProtectionUpdate, SecretProtectionPolicy, SecretProtectionReport,
    TagProtectionAccess, TagProtectionRule,
};
pub use repository_read::{ReadableRepository, RepoRead, RepositoryAccess, RepositoryKey};
pub use repository_settings::{PendingRepositoryDeletion, RepositorySettings};
pub use repository_stars::RepositoryStar;
pub use repository_tag_write::{
    TagPermissions, TagWrite, TagWriteError, TagWritePolicy, TagWriteReservation, tag_permissions,
};
pub use repository_topics::{RepositoryTopicCount, RepositoryTopicMatch};
pub use repository_transfer::{PendingRepositoryTransfer, RepositoryTransferError};
pub use repository_wiki::{WikiWriteError, WikiWriteReservation};
pub use runner_artifact::{
    MAX_RUNNER_ARTIFACT_BYTES, RunnerArtifactDownload, RunnerArtifactError,
    RunnerArtifactReservation, valid_runner_artifact_name,
};
pub use runner_claim::{
    ClaimedJob, RUNNER_HEARTBEAT_GRACE, RUNNER_TOKEN_PREFIX, Runner, RunnerClaim, RunnerExecutor,
    RunnerScope, normalize_runner_label,
};
pub use runner_lease::{
    MAX_RUNNER_LOG_LINE_BYTES, MAX_RUNNER_LOG_LINES, RUNNER_JOB_LEASE, RunnerCompletion,
    RunnerJobContext, RunnerJobLog,
};
pub use runner_management::{RunnerAuditContext, RunnerScopeAccess};
pub use runner_scheduler::{
    RunnerDispatchCandidate, RunnerJobGate, RunnerPipelinePlan, RunnerRouting,
};
pub use saml_state::{SamlAssertionClaim, SamlRequestState};
pub use saved_replies::{SavedReply, SavedReplyError};
pub use scan_report_reads::{DependencyScanReport, SastScanReport};
pub use scan_reports::{CiScanReport, CiScanWrite};
pub use scan_retention::ExpiringScanReport;
pub use search::{EntityHit, IndexedCodeHit, MAX_SEARCH_QUERY_BYTES};
pub use secret_history::{
    SecretHistoryError, SecretHistoryFinding, SecretHistoryJob, SecretHistoryReport,
    SecretHistoryRepository,
};
pub use site_settings::{AdminSiteSettings, SiteSettingsChange, SiteSettingsPatch};
pub use sqlite_import::{ImportCounts, import_sqlite};
pub use ssh_keys::AccountSshKey;
pub use sso_login::{SsoIdentityClaim, SsoKind, SsoLoginError};
pub use sso_providers::{SsoProviderConfigRow, SsoProviderDisplay, SsoProviderVersion};
pub use sso_providers::{
    SsoProviderDefinition, SsoProviderMutation, SsoProviderSummary, SsoProviderWriteError,
};
pub use storage_admin::{
    StorageAdminChange, StorageAdminError, StorageOverview, StorageTrashItem, TrashedAccount,
    TrashedRepository, UserQuotaUsage,
};
pub use storage_maintenance::StorageMaintenanceJob;
pub use system_observability::{
    AuditSinkMetrics, DatabaseMetrics, MetricCounts, SystemImportQueue, SystemQueues,
    SystemRepositorySize, SystemRepositorySizes, SystemRunnerQueue, SystemStorageUsage,
    SystemWebhookQueue,
};
pub use totp_settings::{TotpEnrollment, TotpSettingsError};
pub use trash_purge::TrashResource;
pub use webhooks::{
    DeliveryWebhook, NewRepositoryWebhook, RepositoryWebhook, RepositoryWebhookDelivery,
    WebhookDelivery, WebhookManagementError,
};
pub use workflow_cache::{
    HOST_SHELL_CACHE_PREFIX, WorkflowCacheDeletion, WorkflowCacheReservation, WorkflowCacheScope,
};

use anyhow::{Context, Result, bail};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use std::path::PathBuf;
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub enum Database {
    Sqlite(PathBuf),
    Postgres(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    ReadOnly,
    ReadWrite,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DatabaseStatus {
    Available,
    ReadOnly,
}

#[derive(Default)]
struct PendingReads {
    runner_leases: forged_concurrency::Batches<i64, tokio::sync::Notify>,
    lfs: lfs_read::PendingObjects,
    tokens: authentication::PendingTokens,
    usage: authentication::PendingUsage,
    sessions: forged_concurrency::InFlight<[u8; 32], (), Option<Identity>, sqlx::Error>,
    repositories: repository_read::PendingAccess,
}

macro_rules! snapshot_read {
    ($store:expr, $group:ident, $scope:expr, $key:expr, $conn:ident, $keys:tt, $read:block) => {{
        let reads = &$store.pending_reads.$group;
        match &$store.pool {
            crate::Pool::Sqlite(pool) => reads.execute($scope, $key, pool.acquire(), |mut $conn, $keys| async move $read).await,
            crate::Pool::Postgres(pool) => reads.execute($scope, $key, pool.snapshot_pool().acquire(), |mut $conn, $keys| async move $read).await,
        }
    }};
}
use snapshot_read;

#[derive(Clone)]
pub struct Store {
    pending_reads: std::sync::Arc<PendingReads>,
    pool: Pool,
    access: Access,
    runner_dispatch: std::sync::Arc<tokio::sync::Notify>,
    runner_jobs: std::sync::Arc<tokio::sync::Notify>,
    runner_claimed: std::sync::Arc<tokio::sync::Notify>,
}

#[derive(Clone)]
enum Pool {
    Sqlite(SqlitePool),
    Postgres(postgres::PostgresPool),
}

impl Store {
    fn requested_values<T: serde::Serialize + std::fmt::Display>(
        &self,
        parameter: &str,
        values: &[T],
    ) -> Result<(String, String), sqlx::Error> {
        if let [value] = values {
            return Ok((
                format!("(SELECT CAST({parameter} AS TEXT) AS value)"),
                value.to_string(),
            ));
        }
        let rows = match self.pool {
            Pool::Sqlite(_) => format!("json_each({parameter})"),
            Pool::Postgres(_) => format!("jsonb_array_elements_text(CAST({parameter} AS JSONB))"),
        };
        let input = serde_json::to_string(values).map_err(|e| sqlx::Error::Encode(e.into()))?;
        Ok((rows, input))
    }

    pub async fn open(database: &Database, access: Access) -> Result<Self> {
        let pool = match database {
            Database::Sqlite(path) => {
                let mut options = SqliteConnectOptions::new()
                    .filename(path)
                    .foreign_keys(true)
                    .busy_timeout(Duration::from_secs(5));
                let max_connections = if access == Access::ReadOnly {
                    options = options.read_only(true);
                    4
                } else {
                    options = options
                        .create_if_missing(true)
                        .journal_mode(SqliteJournalMode::Wal)
                        .synchronous(SqliteSynchronous::Normal);
                    1
                };
                Pool::Sqlite(
                    SqlitePoolOptions::new()
                        .max_connections(max_connections)
                        .acquire_timeout(CONNECT_TIMEOUT)
                        .connect_with(options)
                        .await
                        .context("open SQLite database")?,
                )
            }
            Database::Postgres(dsn) => Pool::Postgres(postgres::connect(dsn, access).await?),
        };
        Ok(Self::from_pool(pool, access))
    }

    fn from_pool(pool: Pool, access: Access) -> Self {
        Self {
            pool,
            access,
            pending_reads: Default::default(),
            runner_dispatch: Default::default(),
            runner_jobs: Default::default(),
            runner_claimed: Default::default(),
        }
    }

    /// Wait for SQLite's connection to close so its final WAL checkpoint can finish.
    pub async fn close_sqlite(&self) -> Result<()> {
        let Pool::Sqlite(pool) = &self.pool else {
            return Ok(());
        };
        if self.access == Access::ReadWrite && !pool.is_closed() {
            // Own the sole writer before closing the pool. A connection already
            // returning to SQLx can otherwise become idle while close is
            // waiting for its last permit and miss the pool's idle drain.
            let writer = pool
                .acquire()
                .await
                .context("acquire SQLite writer for shutdown")?;
            let (closed, ()) = tokio::join!(writer.close(), pool.close());
            closed.context("close SQLite writer and finish the WAL checkpoint")?;
        } else {
            pool.close().await;
        }
        Ok(())
    }

    /// Monitor the configured PostgreSQL endpoints for the lifetime of a server.
    pub async fn monitor_postgres_failover(&self) {
        if let Pool::Postgres(pool) = &self.pool {
            pool.monitor().await;
        }
    }

    pub async fn probe(&self) -> Result<DatabaseStatus> {
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query("SELECT 1").execute(pool).await?;
                Ok(DatabaseStatus::Available)
            }
            Pool::Postgres(pool) => {
                let read_only: bool = sqlx::query_scalar(
                    "SELECT pg_is_in_recovery() OR current_setting('transaction_read_only') = 'on'",
                )
                .fetch_one(pool)
                .await?;
                Ok(if read_only {
                    DatabaseStatus::ReadOnly
                } else {
                    DatabaseStatus::Available
                })
            }
        }
    }

    fn require_write_access(&self) -> Result<()> {
        if self.access != Access::ReadWrite {
            bail!("database was opened for inspection");
        }
        Ok(())
    }
}
