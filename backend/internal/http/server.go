// Package http exposes the REST API + smart-http git endpoints + static web embed.
package http

import (
	"net/http"
	"sync"
	"time"

	"github.com/go-chi/chi/v5"
	chimw "github.com/go-chi/chi/v5/middleware"

	"github.com/fengwenxuan/forged/internal/ai"
	"github.com/fengwenxuan/forged/internal/auditsink"
	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/ci"
	"github.com/fengwenxuan/forged/internal/events"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/mcp"
	"github.com/fengwenxuan/forged/internal/notify"
	"github.com/fengwenxuan/forged/internal/oidc"
	"github.com/fengwenxuan/forged/internal/registry"
	"github.com/fengwenxuan/forged/internal/samlauth"
	"github.com/fengwenxuan/forged/internal/storage"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/sysinfo"
	"github.com/fengwenxuan/forged/internal/web"
)

type Deps struct {
	Store          *store.Store
	Auth           *auth.Service
	ReposDir       string
	// Events is typed as events.Sink (interface) rather than *events.Emitter.
	// *events.Emitter satisfies it; tests can pass a recording fake. This
	// follows the same pattern as ci.PipelineStore — narrow the dependency
	// to the contract so handlers can be UT'd in isolation.
	Events         events.Sink
	CI             *ci.Engine
	InternalToken  string
	InternalURL    string
	ArtifactsDir   string
	AssetsDir      string
	AI             *ai.Provider
	SecretKey      []byte
	RateLimitRPS   float64
	RateLimitBurst float64
	Notify         *notify.Service

	// Round 9 — system console
	DataDir     string             // root data dir (for stats + backups)
	DBPath      string             // path to forged.db (for stat size)
	BackupsDir  string             // where /api/admin/system/backup writes archives
	LogBuffer   *sysinfo.LogBuffer // live tail of slog output
	HTTPAddr    string             // for /api/admin/system/config
	SSHAddr     string
	HostKeyPath string // for /api/setup/ssh-fingerprint
	OIDC        *oidc.Registry
	SAML        *samlauth.Registry
	// EnvOIDCNames / EnvSAMLNames are the provider names defined via env vars
	// (FORGED_OIDC_PROVIDERS / FORGED_SAML_PROVIDERS) at boot. The admin SSO
	// API uses this set to mark a provider as "source: env" (immutable) vs.
	// "source: db" (CRUD-able).
	EnvOIDCNames []string
	EnvSAMLNames []string

	// PublicURL is the externally-visible base URL (https://forge.example.com).
	// Empty = derive from request headers per call. SSHPublicHost is the
	// externally-visible host[:port] for ssh:// clone URLs.
	PublicURL     string
	SSHPublicHost string

	// Registry is the on-disk content-addressed package store. nil = registries
	// disabled (handlers return 404 / 503).
	Registry *registry.BlobStore

	// Storage is the housekeeping worker (scrub / GC / fsck queue). nil ok =
	// fsck-on-push becomes a no-op.
	Storage *storage.Worker

	// TrashRetainDays is surfaced to the trash UI ("purge in N days").
	TrashRetainDays int

	// AuditSink fans audit events to file/syslog/webhook sinks. nil = sinks disabled.
	AuditSink *auditsink.Emitter

	// BackupPassphrase enables AES-GCM encryption on manual backup creation.
	BackupPassphrase string
}

type Handler struct {
	store          *store.Store
	auth           *auth.Service
	git            *gitsvc.Service
	events         events.Sink
	ci             *ci.Engine
	ai             *ai.Provider
	mcp            *mcp.Server
	notify         *notify.Service
	secretKey      []byte
	internalToken  string
	internalURL    string
	artifactsDir   string
	assetsDir      string
	rateLimitRPS   float64
	rateLimitBurst float64
	mux            http.Handler

	// runnerJobTokens maps jobID → one-shot token issued at POST /claim and
	// required by POST /jobs/{id}/log + /status. In-memory only — on forged
	// restart, runners holding live jobs MUST re-claim. That's intentional:
	// a runner orphaned by a crash can't keep pushing stale logs after the
	// server has lost track of its claim.
	runnerJobTokens sync.Map // map[int64]string

	// Round 9
	dataDir       string
	dbPath        string
	backupsDir    string
	httpAddr      string
	sshAddr       string
	hostKeyPath   string
	logBuf        *sysinfo.LogBuffer
	repoSizeCache *sysinfo.RepoSizeCache
	oidc          *oidc.Registry
	saml          *samlauth.Registry
	envOIDCNames  map[string]bool
	envSAMLNames  map[string]bool
	publicBase    string // FORGED_PUBLIC_URL, normalized (no trailing slash)
	sshPublicHost string // FORGED_SSH_PUBLIC_HOST or auto-derived
	registry      *registry.BlobStore
	storage       *storage.Worker
	trashRetain   int
	auditSink     *auditsink.Emitter
	backupPass    string
}

func NewHandler(d Deps) *Handler {
	rps := d.RateLimitRPS
	if rps <= 0 {
		rps = 30
	}
	burst := d.RateLimitBurst
	if burst <= 0 {
		burst = 60
	}
	g := gitsvc.New(d.ReposDir)
	h := &Handler{
		store:          d.Store,
		auth:           d.Auth,
		git:            g,
		events:         d.Events,
		ci:             d.CI,
		ai:             d.AI,
		mcp:            mcp.New(d.Store, g),
		notify:         d.Notify,
		secretKey:      d.SecretKey,
		internalToken:  d.InternalToken,
		internalURL:    d.InternalURL,
		artifactsDir:   d.ArtifactsDir,
		assetsDir:      d.AssetsDir,
		rateLimitRPS:   rps,
		rateLimitBurst: burst,
		dataDir:        d.DataDir,
		dbPath:         d.DBPath,
		backupsDir:     d.BackupsDir,
		httpAddr:       d.HTTPAddr,
		sshAddr:        d.SSHAddr,
		hostKeyPath:    d.HostKeyPath,
		logBuf:         d.LogBuffer,
		repoSizeCache:  sysinfo.NewRepoSizeCache(d.ReposDir, 25, 30*time.Second),
		oidc:           d.OIDC,
		saml:           d.SAML,
		envOIDCNames:   stringsToSet(d.EnvOIDCNames),
		envSAMLNames:   stringsToSet(d.EnvSAMLNames),
		publicBase:     normalizePublicURL(d.PublicURL),
		sshPublicHost:  d.SSHPublicHost,
		registry:       d.Registry,
		storage:        d.Storage,
		trashRetain:    d.TrashRetainDays,
		auditSink:      d.AuditSink,
		backupPass:     d.BackupPassphrase,
	}
	h.mux = h.routes()
	// Fail-fast: scan the route table for duplicate (method, path) pairs.
	// chi v5 happens to allow them by overwriting the previous handler;
	// that's how a Phase-7 customer bug snuck in (a route registered both
	// inside and outside the RequireUser middleware group — the protected
	// version silently won, anonymous users got 401 on what was supposed
	// to be public). Better to panic at boot than to ship the regression.
	if err := assertNoDuplicateRoutes(h.mux); err != nil {
		panic("forged: route table corrupted at boot: " + err.Error())
	}
	return h
}

func (h *Handler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	h.mux.ServeHTTP(w, r)
}

func (h *Handler) routes() http.Handler {
	r := chi.NewRouter()
	r.Use(chimw.RequestID)
	r.Use(chimw.RealIP)
	r.Use(chimw.Recoverer)
	r.Use(securityHeadersMiddleware)
	r.Use(bodyLimitMiddleware(defaultMaxBodyBytes))
	r.Use(otelMiddleware)
	r.Use(requestLogMiddleware)
	r.Use(h.auth.LoadUser)
	r.Use(h.maintenanceMiddleware)
	r.Use(h.rateLimitMiddleware(h.rateLimitRPS, h.rateLimitBurst))
	r.Use(h.csrfMiddleware)

	// Internal endpoints (token-auth, called by per-repo pre-receive hook).
	r.Post("/internal/check-push", h.handleCheckPush)

	// Health (no auth)
	r.Get("/api/health", h.handleHealth)
	// k8s probes (no auth, no rate limit, no logging spam — handled in middleware)
	r.Get("/healthz", h.handleLivez)
	r.Get("/readyz", h.handleReadyz)
	r.Get("/livez", h.handleLivez)
	// Prometheus scrape (no auth — restrict via firewall/proxy)
	r.Get("/metrics", h.handleMetrics)
	// First-run setup wizard (no auth, locks itself after first user is created)
	r.Get("/api/setup/status", h.handleSetupStatus)
	r.Post("/api/setup/init", h.handleSetupInit)
	// SSH host fingerprint (public — required for first-time push trust)
	r.Get("/api/setup/ssh-fingerprint", h.handleSSHFingerprint)
	// Public site settings — login/register pages need to know if registration is open
	r.Get("/api/site-settings", h.handlePublicSiteSettings)
	// Public registration (rejected with 403 unless site_settings.allow_registration)
	r.Post("/api/auth/register", h.handleRegister)
	// OIDC SSO (Casdoor / Keycloak / Authentik / Auth0 / Google)
	r.Get("/api/auth/oidc/providers", h.handleOIDCProviders)
	r.Get("/api/auth/oidc/{name}/start", h.handleOIDCStart)
	r.Get("/api/auth/oidc/{name}/callback", h.handleOIDCCallback)
	// SAML 2.0 SP — same shape as OIDC, but with SP metadata + ACS POST.
	r.Get("/api/auth/saml/providers", h.handleSAMLProviders)
	r.Get("/api/auth/saml/{name}/metadata", h.handleSAMLMetadata)
	r.Get("/api/auth/saml/{name}/start", h.handleSAMLStart)
	r.Post("/api/auth/saml/{name}/acs", h.handleSAMLACS)
	// OpenAPI docs (no auth — convenient for tooling)
	r.Get("/api/openapi.json", h.handleOpenAPI)
	r.Get("/api/docs", h.handleOpenAPIUI)
	r.Get("/api/search/entities", h.handleEntitySearch)
	// Discover (no auth — public listing)
	r.Get("/api/discover", h.handleDiscover)
	// Round 23: public OSS browsing
	r.Get("/api/topics/popular", h.handlePopularTopics)
	r.Get("/api/topics/{topic}", h.handleReposByTopic)
	r.Get("/api/activity/global", h.handleGlobalActivity)
	// Round 23: package registries (mounted at root because docker hard-codes /v2)
	if h.registry != nil {
		h.wireRegistryRoutes(r, h.registry)
	}
	// MCP server endpoint (auth optional; enforced per-tool by checking canRead)
	r.Post("/api/mcp/v1", h.handleMCP)

	// CI artifact upload (job token auth, called by running jobs).
	r.Put("/api/ci/artifacts/{name}", h.handleCIArtifactUpload)
	r.Get("/api/ci/artifacts/download/{id}", h.handleArtifactDownload)

	// CI cache download is a capability URL — the ID is obtained from an
	// authenticated /ci/cache/lookup response. Treating it as public lets
	// runners stream blobs without re-authenticating mid-step.
	r.Get("/api/ci/cache/download/{id}", h.handleCacheDownload)

	// Runner protocol. All endpoints authenticate via the Bearer "forged_runner_*"
	// token (csrf.go already exempts Bearer requests). Mounted on the public
	// router so runner agents don't need a session cookie. The log + status
	// callbacks additionally require the per-job token issued at /claim time.
	r.Post("/api/runners/heartbeat", h.handleRunnerHeartbeat)
	r.Post("/api/runners/claim", h.handleRunnerClaim)
	r.Post("/api/runners/jobs/{id}/log", h.handleRunnerJobLog)
	r.Post("/api/runners/jobs/{id}/status", h.handleRunnerJobStatus)

	// Asset download (public-ish; respects repo perms inline)
	r.Get("/{owner}/{name}/releases/download/{tag}/{filename}", h.handleDownloadAsset)

	// Source archive download — the URL pnpm / npm / yarn point at when you
	// write `"foo": "https://<host>/<owner>/<repo>/tar.gz/<sha>"` in
	// package.json. GitHub's `/archive/<ref>.<ext>` AND codeload.github.com's
	// `/tar.gz/<ref>` shapes are both routed here so a drop-in migration from
	// GH only needs to change the host portion of the URL.
	r.Get("/{owner}/{name}/archive/{spec}", h.handleArchiveGithubStyle)
	r.Get(`/{owner}/{name}/{type:tar\.gz|tarball|zipball}/{ref}`, h.handleArchiveCodeloadStyle)

	r.Route("/api", func(r chi.Router) {
		// public
		r.Post("/auth/login", h.handleLogin)
		r.Post("/auth/login/totp", h.handleLoginTOTP)
		r.Post("/auth/logout", h.handleLogout)
		r.Get("/auth/me", h.handleMe)
		r.Post("/auth/forgot-password", h.handleForgotPassword)
		r.Post("/auth/reset-password", h.handleResetPassword)
		r.Post("/auth/verify-email", h.handleConfirmEmailVerify)
		r.Get("/users/{username}", h.handleUserProfile)
		r.Get("/search", h.handleSearch)

		// PUBLIC-REPO READS — these endpoints serve public repos to anonymous
		// callers (matches GitHub/GitLab; a public repo's web page must not
		// require login). Each handler calls h.loadRepo, which checks
		// repo.IsPrivate and returns 401 only when the repo is private + the
		// caller is anonymous. Private repos stay fully protected.
		//
		// Rule of thumb when adding routes: if the endpoint reads data that
		// must appear on a logged-out user's view of a public repo, register
		// it here. Writes + private operations stay in the RequireUser group
		// below.
		r.Get("/repos/{owner}/{name}", h.handleGetRepo)
		r.Get("/repos/{owner}/{name}/branches", h.handleListBranches)
		r.Get("/repos/{owner}/{name}/commits", h.handleListCommits)
		r.Get("/repos/{owner}/{name}/commits/{hash}", h.handleCommitDetail)
		r.Get("/repos/{owner}/{name}/compare", h.handleCompare)
		r.Get("/repos/{owner}/{name}/tree/{ref}/*", h.handleTree)
		r.Get("/repos/{owner}/{name}/blob/{ref}/*", h.handleBlob)
		r.Get("/repos/{owner}/{name}/history/{ref}/*", h.handleFileHistory)
		r.Get("/repos/{owner}/{name}/blame/{ref}/*", h.handleBlame)
		r.Get("/repos/{owner}/{name}/languages", h.handleLanguageStats)
		r.Get("/repos/{owner}/{name}/tags", h.handleListTags)
		r.Get("/repos/{owner}/{name}/releases", h.handleListReleases)
		r.Get("/repos/{owner}/{name}/releases/{tag}", h.handleGetRelease)
		r.Get("/repos/{owner}/{name}/topics", h.handleListRepoTopics)
		r.Get("/repos/{owner}/{name}/license", h.handleGetRepoLicense)
		r.Get("/repos/{owner}/{name}/contributors", h.handleListContributors)
		r.Get("/repos/{owner}/{name}/templates/issue", h.handleListIssueTemplates)
		r.Get("/repos/{owner}/{name}/templates/pr", h.handleGetPRTemplate)
		r.Get("/repos/{owner}/{name}/activity", h.handleRepoActivity)
		// Issues + PRs on public repos are visible without login (mirrors GH/GL).
		r.Get("/repos/{owner}/{name}/prs", h.handleListPRs)
		r.Get("/repos/{owner}/{name}/prs/{number}", h.handleGetPR)
		r.Get("/repos/{owner}/{name}/prs/{number}/diff", h.handleGetPRDiff)
		r.Get("/repos/{owner}/{name}/prs/{number}/comments", h.handleListPRComments)
		r.Get("/repos/{owner}/{name}/pulls", h.handleListPRs)
		r.Get("/repos/{owner}/{name}/pulls/{number}", h.handleGetPR)
		r.Get("/repos/{owner}/{name}/pulls/{number}/diff", h.handleGetPRDiff)
		r.Get("/repos/{owner}/{name}/pulls/{number}/comments", h.handleListPRComments)
		r.Get("/repos/{owner}/{name}/issues", h.handleListIssues)
		r.Get("/repos/{owner}/{name}/issues/{number}", h.handleGetIssue)
		r.Get("/repos/{owner}/{name}/issues/{number}/comments", h.handleListIssueComments)
		r.Get("/repos/{owner}/{name}/labels", h.handleListLabels)
		r.Get("/repos/{owner}/{name}/milestones", h.handleListMilestones)
		r.Get("/repos/{owner}/{name}/prs/{number}/reviews", h.handleListReviewComments)
		r.Get("/repos/{owner}/{name}/pulls/{number}/reviews", h.handleListReviewComments)
		r.Get("/repos/{owner}/{name}/prs/{number}/reviews/list", h.handleListReviews)
		r.Get("/repos/{owner}/{name}/pulls/{number}/reviews/list", h.handleListReviews)

		r.Group(func(r chi.Router) {
			r.Use(auth.RequireUser)

			// repo CRUD
			r.Get("/repos", h.handleListRepos)
			r.Post("/repos", h.handleCreateRepo)
			r.Patch("/repos/{owner}/{name}", h.handleUpdateRepo)
			r.Delete("/repos/{owner}/{name}", h.handleDeleteRepo)

			// collaborators
			r.Get("/repos/{owner}/{name}/collaborators", h.handleListCollaborators)
			r.Post("/repos/{owner}/{name}/collaborators", h.handleAddCollaborator)
			r.Delete("/repos/{owner}/{name}/collaborators/{user_id}", h.handleRemoveCollaborator)

			// pull requests (writes; reads are public — see top of /api block).
			r.Post("/repos/{owner}/{name}/prs", h.handleCreatePR)
			r.Post("/repos/{owner}/{name}/prs/{number}/comments", h.handleAddPRComment)
			r.Post("/repos/{owner}/{name}/prs/{number}/action", h.handlePRAction)
			r.Post("/repos/{owner}/{name}/pulls", h.handleCreatePR)
			r.Post("/repos/{owner}/{name}/pulls/{number}/comments", h.handleAddPRComment)
			r.Post("/repos/{owner}/{name}/pulls/{number}/action", h.handlePRAction)

			// issues (writes; reads are public)
			r.Post("/repos/{owner}/{name}/issues", h.handleCreateIssue)
			r.Post("/repos/{owner}/{name}/issues/{number}/comments", h.handleAddIssueComment)
			r.Post("/repos/{owner}/{name}/issues/{number}/action", h.handleIssueAction)

			// webhooks. Both /webhooks and /hooks (GitHub-compat) are accepted.
			r.Get("/repos/{owner}/{name}/webhooks", h.handleListWebhooks)
			r.Post("/repos/{owner}/{name}/webhooks", h.handleCreateWebhook)
			r.Delete("/repos/{owner}/{name}/webhooks/{id}", h.handleDeleteWebhook)
			r.Get("/repos/{owner}/{name}/hooks", h.handleListWebhooks)
			r.Post("/repos/{owner}/{name}/hooks", h.handleCreateWebhook)
			r.Delete("/repos/{owner}/{name}/hooks/{id}", h.handleDeleteWebhook)

			// CI
			r.Get("/repos/{owner}/{name}/pipelines", h.handleListPipelines)
			r.Get("/repos/{owner}/{name}/pipelines/{id}", h.handleGetPipeline)
			r.Post("/repos/{owner}/{name}/pipelines/{id}/cancel", h.handleCancelPipeline)
			r.Post("/repos/{owner}/{name}/pipelines/{id}/retry", h.handleRetryPipeline)
			r.Get("/repos/{owner}/{name}/pipelines/{id}/artifacts", h.handleListArtifacts)
			r.Get("/repos/{owner}/{name}/jobs/{job_id}/logs", h.handleJobLogs)
			r.Get("/repos/{owner}/{name}/jobs/{job_id}/logs/stream", h.handleJobLogsStream)

			// branch protection
			r.Get("/repos/{owner}/{name}/protections", h.handleListProtections)
			r.Post("/repos/{owner}/{name}/protections", h.handleCreateProtection)
			r.Delete("/repos/{owner}/{name}/protections/{id}", h.handleDeleteProtection)

			// PR review (inline) comments — writes only; listing is public above.
			r.Post("/repos/{owner}/{name}/prs/{number}/reviews", h.handleAddReviewComment)
			r.Post("/repos/{owner}/{name}/prs/{number}/reviews/{id}/apply", h.handleApplySuggestion)

			// Batch review: one submit groups a verdict + body + N inline
			// comments under a single pr_reviews row. (Added in migration
			// 0020.) Listing is public above; submit needs auth.
			r.Post("/repos/{owner}/{name}/prs/{number}/reviews/submit", h.handleSubmitReview)
			r.Post("/repos/{owner}/{name}/pulls/{number}/reviews/submit", h.handleSubmitReview)

			// Thread resolve / unresolve. The "Resolve conversation" /
			// "Unresolve" buttons. Body: {file, line}.
			r.Post("/repos/{owner}/{name}/prs/{number}/threads/resolve", h.handleResolveThread)
			r.Post("/repos/{owner}/{name}/prs/{number}/threads/unresolve", h.handleUnresolveThread)
			r.Post("/repos/{owner}/{name}/pulls/{number}/threads/resolve", h.handleResolveThread)
			r.Post("/repos/{owner}/{name}/pulls/{number}/threads/unresolve", h.handleUnresolveThread)

			// Dismiss a reviewer's verdict (requires write access).
			r.Delete("/repos/{owner}/{name}/prs/{number}/reviewers/{user_id}/verdict", h.handleDismissReview)
			r.Delete("/repos/{owner}/{name}/pulls/{number}/reviewers/{user_id}/verdict", h.handleDismissReview)

			// tags + releases (writes; reads are public)
			r.Post("/repos/{owner}/{name}/releases", h.handleCreateRelease)
			r.Patch("/repos/{owner}/{name}/releases/{tag}", h.handleUpdateRelease)
			r.Delete("/repos/{owner}/{name}/releases/{tag}", h.handleDeleteRelease)
			r.Put("/repos/{owner}/{name}/releases/{tag}/assets/{filename}", h.handleUploadAsset)

			// stars + archive (writes; activity feed is public)
			r.Get("/repos/{owner}/{name}/star", h.handleStarStatus)
			r.Post("/repos/{owner}/{name}/star", h.handleStar)
			r.Delete("/repos/{owner}/{name}/star", h.handleUnstar)
			r.Post("/repos/{owner}/{name}/archive", h.handleArchive)

			// fork
			r.Post("/repos/{owner}/{name}/fork", h.handleFork)

			// wiki
			r.Get("/repos/{owner}/{name}/wiki/pages", h.handleListWikiPages)
			r.Get("/repos/{owner}/{name}/wiki/pages/{page}", h.handleGetWikiPage)
			r.Put("/repos/{owner}/{name}/wiki/pages/{page}", h.handleWriteWikiPage)
			r.Delete("/repos/{owner}/{name}/wiki/pages/{page}", h.handleDeleteWikiPage)

			// workflow_dispatch
			r.Post("/repos/{owner}/{name}/pipelines/dispatch", h.handleWorkflowDispatch)

			// admin
			r.Get("/admin/users", h.handleAdminUsers)
			r.Post("/admin/users", h.handleAdminCreateUser)
			r.Delete("/admin/users/{username}", h.handleAdminDeleteUser)
			// R17: admin per-user ops
			r.Post("/admin/users/{username}/reset-password", h.handleAdminResetPassword)
			r.Post("/admin/users/{username}/admin", h.handleAdminToggleAdmin)
			r.Post("/admin/users/{username}/disable-totp", h.handleAdminDisableTOTP)
			// User autocomplete (any signed-in user)
			r.Get("/users/search", h.handleUserSearch)
			// AI codebase Q&A (read perms checked per-repo)
			r.Post("/repos/{owner}/{name}/ai/ask", h.handleRepoAsk)
			r.Post("/repos/{owner}/{name}/ai/ask/stream", h.handleRepoAskStream)
			r.Post("/repos/{owner}/{name}/init-workflow", h.handleInitWorkflow)
			r.Get("/admin/site-settings", h.handleAdminSiteSettings)
			r.Patch("/admin/site-settings", h.handleAdminSiteSettings)
			r.Get("/admin/repos", h.handleAdminRepos)
			r.Get("/admin/activity", h.handleAdminActivity)
			// SSO admin (runtime CRUD of SAML/OIDC providers — no restart)
			r.Get("/admin/sso/providers", h.handleListSSOProviders)
			r.Post("/admin/sso/providers", h.handleCreateSSOProvider)
			r.Delete("/admin/sso/providers/{kind}/{name}", h.handleDeleteSSOProvider)
			// Threshold alerts (queue jam, disk full, push failures, ...)
			r.Get("/admin/alerts", h.handleListAlerts)
			r.Post("/admin/alerts", h.handleUpsertAlert)
			r.Delete("/admin/alerts/{id}", h.handleDeleteAlert)
			r.Post("/admin/alerts/{id}/test", h.handleTestAlert)

			// account settings
			r.Patch("/account", h.handleUpdateAccount)
			r.Post("/account/password", h.handleChangePassword)
			r.Post("/account/delete", h.handleDeleteAccount)
			r.Get("/account/totp", h.handleTOTPStatus)
			r.Post("/account/totp/enroll", h.handleTOTPEnroll)
			r.Post("/account/totp/verify", h.handleTOTPVerify)
			r.Post("/account/totp/disable", h.handleTOTPDisable)
			r.Get("/account/gpg-keys", h.handleListGPGKeys)
			r.Post("/account/gpg-keys", h.handleAddGPGKey)
			r.Delete("/account/gpg-keys/{id}", h.handleDeleteGPGKey)

			// R11: account recovery
			r.Post("/account/email/send-verification", h.handleSendEmailVerify)
			r.Post("/account/totp/recovery-codes", h.handleGenerateRecoveryCodes)
			r.Get("/account/totp/recovery-codes", h.handleRecoveryCodeStatus)
			r.Get("/account/sessions", h.handleListSessions)
			r.Get("/account/login-history", h.handleListMyLoginHistory)
			r.Get("/account/notif-prefs", h.handleGetNotifPrefs)
			r.Put("/account/notif-prefs", h.handleSetNotifPrefs)
			// Org policies
			r.Get("/orgs/{name}/policy", h.handleGetOrgPolicy)
			r.Put("/orgs/{name}/policy", h.handleUpdateOrgPolicy)
			// Audit sinks (admin)
			r.Get("/admin/audit-sinks", h.handleListAuditSinks)
			r.Post("/admin/audit-sinks", h.handleCreateAuditSink)
			r.Put("/admin/audit-sinks/{id}", h.handleUpdateAuditSink)
			r.Delete("/admin/audit-sinks/{id}", h.handleDeleteAuditSink)
			// Site-wide 2FA
			r.Put("/admin/site/require-2fa", h.handleSet2FAGlobal)
			r.Delete("/account/sessions/{prefix}", h.handleRevokeSession)
			r.Post("/account/sessions/revoke-others", h.handleRevokeOtherSessions)

			// R11: webhook deliveries history
			r.Get("/repos/{owner}/{name}/webhooks/{id}/deliveries", h.handleListDeliveries)

			// PR draft toggle
			r.Post("/repos/{owner}/{name}/prs/{number}/draft", h.handlePRSetDraft)

			// commit signature verification (public — read-only metadata)
			r.Get("/repos/{owner}/{name}/commits/{hash}/verify", h.handleVerifyCommit)

			// admin: maintenance mode (GET status, POST toggle)
			r.Get("/admin/maintenance", h.handleMaintenance)
			r.Post("/admin/maintenance", h.handleMaintenance)
			r.Get("/admin/audit.csv", h.handleAuditExport)

			// admin: system console (Round 9)
			r.Get("/admin/system/stats", h.handleSystemStats)
			r.Get("/admin/system/storage", h.handleSystemStorage)
			r.Get("/admin/system/queues", h.handleSystemQueues)
			r.Get("/admin/system/services", h.handleSystemServices)
			r.Get("/admin/system/logs", h.handleSystemLogs)
			r.Get("/admin/system/config", h.handleSystemConfig)
			// R16: admin sanity tests + empty-repo onboarding init
			r.Post("/admin/test-smtp", h.handleTestSMTP)
			r.Post("/admin/test-ai", h.handleTestAI)
			r.Get("/repos/{owner}/{name}/empty-state", h.handleRepoEmptyState)
			r.Get("/repos/{owner}/{name}/clone-urls", h.handleRepoCloneURLs)
			r.Get("/repos/{owner}/{name}/insights", h.handleRepoInsights)

			// Round 29: Environments + Deployments
			r.Get("/repos/{owner}/{name}/environments", h.handleListEnvironments)
			r.Post("/repos/{owner}/{name}/environments", h.handleCreateOrUpdateEnvironment)
			r.Delete("/repos/{owner}/{name}/environments/{env}", h.handleDeleteEnvironment)
			r.Post("/repos/{owner}/{name}/environments/{env}/deployments", h.handleCreateDeployment)
			r.Get("/repos/{owner}/{name}/deployments", h.handleListDeployments)
			r.Patch("/repos/{owner}/{name}/deployments/{id}", h.handleUpdateDeployment)
			r.Post("/repos/{owner}/{name}/deployments/{id}/approve", h.handleApproveDeployment)
			r.Post("/repos/{owner}/{name}/deployments/{id}/reject", h.handleRejectDeployment)

			// Runner registration / listing / deletion. Permission checks live
			// in each handler. The heartbeat + claim endpoints are on the
			// public router above (Bearer auth, no session cookie).
			r.Post("/runners", h.handleCreateRunner)
			r.Get("/runners", h.handleListRunners)
			r.Delete("/runners/{id}", h.handleDeleteRunner)

			// CI cache: lookup + upload are authenticated repo writers; the
			// download endpoint is on the public router (capability URL).
			r.Post("/repos/{owner}/{name}/ci/cache/lookup", h.handleCacheLookup)
			r.Post("/repos/{owner}/{name}/ci/cache/upload", h.handleCacheUpload)

			// AI-native endpoints (migration 0022).
			//   commit-msg-from-diff: takes base+head refs and computes the
			//     diff server-side (saves the client from sending the whole
			//     diff over HTTPS just to ask for a one-line commit message)
			//   search/semantic: embedding-based code search
			//   ai/reindex: kicks off a background indexer for the repo
			//   pipelines/{id}/diagnoses: list AI-generated job failure
			//     diagnoses (written by the engine auto-diagnose hook when
			//     FORGED_AI_AUTO_DIAGNOSE_FAILURES is on)
			r.Post("/repos/{owner}/{name}/ai/commit-msg-from-diff", h.handleAICommitMessageFromDiff)
			r.Post("/repos/{owner}/{name}/search/semantic", h.handleSemanticSearch)
			r.Post("/repos/{owner}/{name}/ai/reindex", h.handleReindex)
			r.Get("/repos/{owner}/{name}/pipelines/{id}/diagnoses", h.handleListPipelineDiagnoses)

			// Round 23: OSS-collab features (writes only; reads moved to the
			// public top-level block so anonymous visitors can see a public
			// repo's topics / license / contributors / templates without
			// signing in).
			r.Put("/repos/{owner}/{name}/topics", h.handleSetRepoTopics)
			r.Post("/repos/{owner}/{name}/license/refresh", h.handleRefreshRepoLicense)
			r.Post("/repos/{owner}/{name}/contributors/refresh", h.handleRefreshContributors)
			r.Get("/repos/{owner}/{name}/fork-sources", h.handleListForkSources)
			r.Post("/repos/{owner}/{name}/cross-fork-prs", h.handleCreateCrossForkPR)
			// Audit log (admin-only enforced inside the handler)
			r.Get("/admin/audit", h.handleListAuditEvents)

			// Round 24: storage admin (trash + dashboard + quotas)
			r.Get("/admin/storage", h.handleStorageOverview)
			r.Get("/admin/trash", h.handleListTrash)
			r.Post("/admin/trash/{kind}/{id}/restore", h.handleRestoreTrash)
			r.Put("/admin/users/{id}/quota", h.handleSetUserQuota)
			r.Post("/admin/repos/{id}/health/clear", h.handleClearRepoHealth)
			r.Get("/account/quota", h.handleGetMyQuota)

			// Registry token management (per-user)
			r.Get("/registry/tokens", h.handleListRegistryTokens)
			r.Post("/registry/tokens", h.handleCreateRegistryToken)
			r.Delete("/registry/tokens/{id}", h.handleDeleteRegistryToken)
			// Package read API (web UI)
			r.Get("/packages", h.handleListPackages)
			r.Get("/packages/{owner}", h.handleListPackages)
			r.Get("/packages/{owner}/{registry}/{name}", h.handleGetPackage)
			r.Post("/repos/{owner}/{name}/init", h.handleInitRepoREADME)

			r.Get("/admin/system/backups", h.handleSystemBackupList)
			r.Post("/admin/system/backups", h.handleSystemBackupCreate)
			r.Get("/admin/system/backups/{file}/download", h.handleSystemBackupDownload)
			r.Post("/admin/system/backups/prune", h.handleSystemBackupPrune)
			r.Delete("/admin/system/backups/{file}", h.handleSystemBackupDelete)

			// File edit / delete via web UI
			r.Put("/repos/{owner}/{name}/files", h.handleFileEdit)
			r.Delete("/repos/{owner}/{name}/files", h.handleFileDelete)

			// Reactions (polymorphic on comment kind)
			r.Get("/comments/pr/{id}/reactions", h.reactionRoute(store.ReactionPRComment))
			r.Post("/comments/pr/{id}/reactions", h.reactionRoute(store.ReactionPRComment))
			r.Delete("/comments/pr/{id}/reactions", h.reactionRoute(store.ReactionPRComment))
			r.Get("/comments/issue/{id}/reactions", h.reactionRoute(store.ReactionIssueComment))
			r.Post("/comments/issue/{id}/reactions", h.reactionRoute(store.ReactionIssueComment))
			r.Delete("/comments/issue/{id}/reactions", h.reactionRoute(store.ReactionIssueComment))
			r.Get("/comments/review/{id}/reactions", h.reactionRoute(store.ReactionReviewComment))
			r.Post("/comments/review/{id}/reactions", h.reactionRoute(store.ReactionReviewComment))
			r.Delete("/comments/review/{id}/reactions", h.reactionRoute(store.ReactionReviewComment))

			// GitHub / generic git URL import
			r.Post("/import", h.handleImportStart)
			r.Get("/import/{id}", h.handleImportStatus)
			r.Get("/imports", h.handleImportList)

			// Bulk: enumerate every repo in a GitHub org / user account and
			// kick off N concurrent single-repo imports. Body schema +
			// per-item filtering documented in api_import_org.go.
			r.Post("/import-from-github", h.handleImportFromGitHub)

			// Orgs
			r.Post("/orgs", h.handleCreateOrg)
			r.Get("/orgs/{name}", h.handleGetOrg)
			r.Patch("/orgs/{name}", h.handleUpdateOrg)
			r.Post("/orgs/{name}/members", h.handleAddOrgMember)
			r.Delete("/orgs/{name}/members/{username}", h.handleRemoveOrgMember)
			r.Get("/my/orgs", h.handleMyOrgs)

			// Repo transfer
			r.Post("/repos/{owner}/{name}/transfer", h.handleTransferRepo)

			// Body reactions
			r.Get("/repos/{owner}/{name}/prs/{number}/reactions", h.bodyReactionRoute("pr"))
			r.Post("/repos/{owner}/{name}/prs/{number}/reactions", h.bodyReactionRoute("pr"))
			r.Delete("/repos/{owner}/{name}/prs/{number}/reactions", h.bodyReactionRoute("pr"))
			r.Get("/repos/{owner}/{name}/issues/{number}/reactions", h.bodyReactionRoute("issue"))
			r.Post("/repos/{owner}/{name}/issues/{number}/reactions", h.bodyReactionRoute("issue"))
			r.Delete("/repos/{owner}/{name}/issues/{number}/reactions", h.bodyReactionRoute("issue"))

			// Saved replies
			r.Get("/account/saved-replies", h.handleListSavedReplies)
			r.Post("/account/saved-replies", h.handleCreateSavedReply)
			r.Delete("/account/saved-replies/{id}", h.handleDeleteSavedReply)

			// AI
			r.Get("/ai/status", h.handleAIStatus)
			r.Post("/repos/{owner}/{name}/prs/{number}/ai-review", h.handleAIReviewPR)
			r.Post("/repos/{owner}/{name}/prs/{number}/ai-nudge", h.handleAINudgePR)
			r.Post("/repos/{owner}/{name}/ai/risk-files", h.handleAIRiskFiles)
			// R19 streaming AI variants
			r.Post("/ai/commit-msg/stream", h.handleAICommitMsgStream)
			r.Post("/ai/explain/stream", h.handleAIExplainStream)
			r.Post("/repos/{owner}/{name}/pipelines/{id}/ai-diagnose/stream", h.handleAIDiagnoseStream)
			r.Post("/ai/explain", h.handleAIExplain)
			r.Post("/ai/commit-msg", h.handleAICommitMessage)
			r.Post("/repos/{owner}/{name}/pipelines/{id}/ai-diagnose", h.handleAIDiagnosePipeline)

			// Labels (writes; list moved to the public top-level block)
			r.Post("/repos/{owner}/{name}/labels", h.handleCreateLabel)
			r.Delete("/repos/{owner}/{name}/labels/{id}", h.handleDeleteLabel)
			r.Put("/repos/{owner}/{name}/issues/{number}/labels", h.handleSetIssueLabels)
			r.Put("/repos/{owner}/{name}/prs/{number}/labels", h.handleSetPRLabels)

			// Milestones (writes; list moved to public)
			r.Post("/repos/{owner}/{name}/milestones", h.handleCreateMilestone)

			// Reviewers
			r.Get("/repos/{owner}/{name}/prs/{number}/reviewers", h.handleListReviewers)
			r.Post("/repos/{owner}/{name}/prs/{number}/reviewers", h.handleRequestReviewer)
			r.Delete("/repos/{owner}/{name}/prs/{number}/reviewers/{user_id}", h.handleRemoveReviewer)
			r.Post("/repos/{owner}/{name}/prs/{number}/review-action", h.handleReviewerAction)

			// Auto-merge (migration 0024): arm a PR so the engine merges it
			// the moment the next pipeline goes green + the merge gate is
			// satisfied. Disarms automatically on source-branch push.
			r.Put("/repos/{owner}/{name}/pulls/{number}/auto-merge", h.handleEnableAutoMerge)
			r.Delete("/repos/{owner}/{name}/pulls/{number}/auto-merge", h.handleDisableAutoMerge)
			r.Put("/repos/{owner}/{name}/prs/{number}/auto-merge", h.handleEnableAutoMerge)
			r.Delete("/repos/{owner}/{name}/prs/{number}/auto-merge", h.handleDisableAutoMerge)

			// Manual job trigger (workflow YAML `when: manual`): flip a job
			// out of manual_pending so the engine runs it. Used for gated
			// deploys.
			r.Post("/repos/{owner}/{name}/pipelines/{pipeline_id}/jobs/{job_id}/trigger", h.handleTriggerManualJob)

			// Subgroups (migration 0027) — nested groups. chi can't handle
			// wildcards in the middle of a path (the slashes in
			// "novel-isr/front" would confuse routing), so the group's
			// hierarchical path is passed as a body field on POST and a
			// query param on GET.
			r.Post("/groups/subgroups", h.handleCreateSubgroup)
			r.Get("/groups/subgroups", h.handleListSubgroups)
			r.Get("/groups/by-path", h.handleResolveGroupByPath)

			// Issue boards (migration 0026) — repo-scoped kanban on top of
			// existing issues + labels.
			r.Get("/repos/{owner}/{name}/boards", h.handleListIssueBoards)
			r.Post("/repos/{owner}/{name}/boards", h.handleCreateIssueBoard)
			r.Get("/repos/{owner}/{name}/boards/{board_id}", h.handleGetIssueBoard)
			r.Delete("/repos/{owner}/{name}/boards/{board_id}", h.handleDeleteIssueBoard)
			r.Post("/repos/{owner}/{name}/boards/{board_id}/columns", h.handleAddBoardColumn)
			r.Delete("/repos/{owner}/{name}/boards/{board_id}/columns/{col_id}", h.handleDeleteBoardColumn)
			r.Post("/repos/{owner}/{name}/boards/{board_id}/cards", h.handlePlaceCard)
			r.Delete("/repos/{owner}/{name}/boards/{board_id}/cards/{issue_id}", h.handleRemoveCard)

			// CI secrets
			r.Get("/repos/{owner}/{name}/secrets", h.handleListSecrets)
			r.Put("/repos/{owner}/{name}/secrets", h.handlePutSecret)
			r.Delete("/repos/{owner}/{name}/secrets/{secret_name}", h.handleDeleteSecret)

			// Watch + Notifications
			r.Get("/repos/{owner}/{name}/watch", h.handleWatchStatus)
			r.Post("/repos/{owner}/{name}/watch", h.handleWatch)
			r.Delete("/repos/{owner}/{name}/watch", h.handleUnwatch)
			r.Get("/notifications", h.handleListNotifications)
			r.Get("/notifications/unread-count", h.handleUnreadCount)
			r.Post("/notifications/{id}/read", h.handleMarkRead)
			r.Post("/notifications/read-all", h.handleMarkAllRead)

			// user-scoped
			r.Get("/user/keys", h.handleListKeys)
			r.Post("/user/keys", h.handleAddKey)
			r.Delete("/user/keys/{id}", h.handleDeleteKey)

			r.Get("/user/tokens", h.handleListTokens)
			r.Post("/user/tokens", h.handleCreateToken)
			r.Delete("/user/tokens/{id}", h.handleDeleteToken)
		})
	})

	// Smart-HTTP git protocol
	r.Get("/{owner}/{name}.git/info/refs", h.handleGitInfoRefs)
	r.Post("/{owner}/{name}.git/git-upload-pack", h.handleGitUploadPack)
	r.Post("/{owner}/{name}.git/git-receive-pack", h.handleGitReceivePack)

	// Git LFS (migration 0025). All three routes auth via Basic (PAT) like
	// the rest of smart-http; csrf.go's smart-http path-prefix already
	// exempts /<owner>/<name>.git/.
	r.Post("/{owner}/{name}.git/info/lfs/objects/batch", h.handleLFSBatch)
	r.Put("/{owner}/{name}.git/info/lfs/objects/{oid}", h.handleLFSUpload)
	r.Get("/{owner}/{name}.git/info/lfs/objects/{oid}", h.handleLFSDownload)

	// Static frontend (SPA)
	r.Get("/*", web.Handler())

	return r
}
