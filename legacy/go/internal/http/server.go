// Package http exposes the REST API + smart-http git endpoints + static web embed.
//
// This package is the composition root: it builds the shared dependency
// bundle (httpx.Server), the middleware chain, health/metrics endpoints and
// the single route table below. Handlers live in domain sub-packages
// (githttp, repo, pull, issue, pipeline, packages, admin, account, org,
// aiapi, notification, explore, migrate, apidocs), each of which embeds
// *httpx.Server and imports nothing but httpx from this tree. Keeping the
// route table in one place makes the public vs. RequireUser split auditable.
package http

import (
	"context"
	"net/http"
	"time"

	"github.com/go-chi/chi/v5"
	chimw "github.com/go-chi/chi/v5/middleware"

	"github.com/fengwenxuan/forged/internal/ai"
	"github.com/fengwenxuan/forged/internal/argocd"
	"github.com/fengwenxuan/forged/internal/auditsink"
	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/ci"
	"github.com/fengwenxuan/forged/internal/depreport"
	"github.com/fengwenxuan/forged/internal/events"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/account"
	"github.com/fengwenxuan/forged/internal/http/admin"
	"github.com/fengwenxuan/forged/internal/http/aiapi"
	"github.com/fengwenxuan/forged/internal/http/apidocs"
	"github.com/fengwenxuan/forged/internal/http/explore"
	"github.com/fengwenxuan/forged/internal/http/githttp"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/http/issue"
	"github.com/fengwenxuan/forged/internal/http/migrate"
	"github.com/fengwenxuan/forged/internal/http/notification"
	"github.com/fengwenxuan/forged/internal/http/org"
	"github.com/fengwenxuan/forged/internal/http/packages"
	"github.com/fengwenxuan/forged/internal/http/pipeline"
	"github.com/fengwenxuan/forged/internal/http/pull"
	"github.com/fengwenxuan/forged/internal/http/repo"
	"github.com/fengwenxuan/forged/internal/mcp"
	"github.com/fengwenxuan/forged/internal/mirror"
	"github.com/fengwenxuan/forged/internal/notify"
	"github.com/fengwenxuan/forged/internal/objectstore"
	"github.com/fengwenxuan/forged/internal/oidc"
	"github.com/fengwenxuan/forged/internal/passkey"
	"github.com/fengwenxuan/forged/internal/registry"
	"github.com/fengwenxuan/forged/internal/samlauth"
	"github.com/fengwenxuan/forged/internal/storage"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/sysinfo"
	"github.com/fengwenxuan/forged/internal/web"
)

type Deps struct {
	Store    *store.Store
	Auth     *auth.Service
	ReposDir string
	// Events is typed as events.Sink (interface) rather than *events.Emitter.
	// *events.Emitter satisfies it; tests can pass a recording fake. This
	// follows the same pattern as ci.PipelineStore — narrow the dependency
	// to the contract so handlers can be UT'd in isolation.
	Events                   events.Sink
	CI                       *ci.Engine
	DependencyRescan         *depreport.OSVClient
	DependencyRescanInterval time.Duration
	InternalToken            string
	InternalURL              string
	PushJournal              *gitsvc.PushJournal
	ArtifactsDir             string
	AssetsDir                string
	ObjectStorage            objectstore.Store
	AI                       *ai.Provider
	ArgoCD                   *argocd.Provider
	SecretKey                []byte
	PushMirrorPolicy         mirror.Policy
	RateLimitRPS             float64
	RateLimitBurst           float64
	TrustedProxyCIDRs        []string
	Notify                   *notify.Service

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
	BackupPassphrase    string
	BackupScheduleHours int
	CreateBackup        func(context.Context) (string, error)
}

// Handler is the composition root: it owns the shared dependency bundle
// (*httpx.Server), the middleware chain, and the route table that mounts
// every domain package's handlers.
type Handler struct {
	*httpx.Server

	mux                 http.Handler
	backupScheduleHours int

	// Domain handlers; each embeds the same *httpx.Server.
	gitHTTP       *githttp.Handler
	repos         *repo.Handler
	pulls         *pull.Handler
	issues        *issue.Handler
	pipelines     *pipeline.Handler
	packages      *packages.Handler
	admin         *admin.Handler
	account       *account.Handler
	orgs          *org.Handler
	aiAPI         *aiapi.Handler
	notifications *notification.Handler
	explore       *explore.Handler
	migrate       *migrate.Handler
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
	srv := &httpx.Server{
		Store:                    d.Store,
		Auth:                     d.Auth,
		Git:                      g,
		Events:                   d.Events,
		CI:                       d.CI,
		DependencyRescan:         d.DependencyRescan,
		DependencyRescanInterval: d.DependencyRescanInterval,
		ArgoCD:                   d.ArgoCD,
		AI:                       d.AI,
		MCP:                      mcp.New(d.Store, g),
		Notify:                   d.Notify,
		SecretKey:                d.SecretKey,
		InternalToken:            d.InternalToken,
		InternalURL:              d.InternalURL,
		PushJournal:              d.PushJournal,
		PushMirrors:              mirror.New(d.Store, g, d.SecretKey, d.PushMirrorPolicy),
		Passkeys:                 passkey.New(d.Store, d.PublicURL),
		ArtifactsDir:             d.ArtifactsDir,
		AssetsDir:                d.AssetsDir,
		ObjectStorage:            d.ObjectStorage,
		DataDir:                  d.DataDir,
		DBPath:                   d.DBPath,
		BackupsDir:               d.BackupsDir,
		HTTPAddr:                 d.HTTPAddr,
		SSHAddr:                  d.SSHAddr,
		HostKeyPath:              d.HostKeyPath,
		LogBuf:                   d.LogBuffer,
		RepoSizeCache:            sysinfo.NewRepoSizeCache(d.ReposDir, 25, 30*time.Second),
		OIDC:                     d.OIDC,
		SAML:                     d.SAML,
		EnvOIDCNames:             stringsToSet(d.EnvOIDCNames),
		EnvSAMLNames:             stringsToSet(d.EnvSAMLNames),
		PublicBase:               httpx.NormalizePublicURL(d.PublicURL),
		SSHPublicHost:            d.SSHPublicHost,
		Registry:                 d.Registry,
		Storage:                  d.Storage,
		TrashRetain:              d.TrashRetainDays,
		AuditSink:                d.AuditSink,
		BackupPass:               d.BackupPassphrase,
		CreateBackup:             d.CreateBackup,

		RateLimitRPS:   rps,
		RateLimitBurst: burst,
	}
	h := &Handler{
		Server:              srv,
		backupScheduleHours: d.BackupScheduleHours,
		gitHTTP:             githttp.New(srv),
		repos:               repo.New(srv),
		pulls:               pull.New(srv),
		issues:              issue.New(srv),
		pipelines:           pipeline.New(srv),
		packages:            packages.New(srv),
		admin:               admin.New(srv),
		account:             account.New(srv),
		orgs:                org.New(srv),
		aiAPI:               aiapi.New(srv),
		notifications:       notification.New(srv),
		explore:             explore.New(srv),
		migrate:             migrate.New(srv),
	}
	h.mux = h.routes(d.TrustedProxyCIDRs)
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

func stringsToSet(s []string) map[string]bool {
	out := map[string]bool{}
	for _, v := range s {
		out[v] = true
	}
	return out
}

func (h *Handler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	h.mux.ServeHTTP(w, r)
}

func (h *Handler) routes(trustedProxyCIDRs []string) http.Handler {
	r := chi.NewRouter()
	r.Use(chimw.RequestID)
	r.Use(chimw.ClientIPFromRemoteAddr)
	r.Use(proxyHeaders(trustedProxyCIDRs))
	r.Use(chimw.Recoverer)
	r.Use(securityHeadersMiddleware)
	r.Use(bodyLimitMiddleware(defaultMaxBodyBytes))
	r.Use(otelMiddleware)
	r.Use(requestLogMiddleware)
	r.Use(h.Auth.LoadUser)
	r.Use(h.maintenanceMiddleware)
	r.Use(h.rateLimitMiddleware(h.RateLimitRPS, h.RateLimitBurst))
	r.Use(h.csrfMiddleware)

	// Internal endpoints (token-auth, called by per-repo pre-receive hook).
	r.Post("/internal/check-push", h.gitHTTP.CheckPush)
	r.Post("/internal/scan-push", h.gitHTTP.ScanPush)

	// Health (no auth)
	r.Get("/api/health", h.handleHealth)
	// k8s probes (no auth, no rate limit, no logging spam — handled in middleware)
	r.Get("/healthz", h.handleLivez)
	r.Get("/readyz", h.handleReadyz)
	r.Get("/livez", h.handleLivez)
	// Prometheus scrape (no auth — restrict via firewall/proxy)
	r.Get("/metrics", h.handleMetrics)
	// First-run setup wizard (no auth, locks itself after first user is created)
	r.Get("/api/setup/status", h.admin.SetupStatus)
	r.Post("/api/setup/init", h.admin.SetupInit)
	// SSH host fingerprint (public — required for first-time push trust)
	r.Get("/api/setup/ssh-fingerprint", h.admin.SSHFingerprint)
	// Public site settings — login/register pages need to know if registration is open
	r.Get("/api/site-settings", h.admin.PublicSiteSettings)
	// Public registration (rejected with 403 unless site_settings.allow_registration)
	r.Post("/api/auth/register", h.account.Register)
	// OIDC SSO (Casdoor / Keycloak / Authentik / Auth0 / Google)
	r.Get("/api/auth/oidc/providers", h.account.OIDCProviders)
	r.Get("/api/auth/oidc/{name}/start", h.account.OIDCStart)
	r.Get("/api/auth/oidc/{name}/callback", h.account.OIDCCallback)
	// SAML 2.0 SP — same shape as OIDC, but with SP metadata + ACS POST.
	r.Get("/api/auth/saml/providers", h.account.SAMLProviders)
	r.Get("/api/auth/saml/{name}/metadata", h.account.SAMLMetadata)
	r.Get("/api/auth/saml/{name}/start", h.account.SAMLStart)
	r.Post("/api/auth/saml/{name}/acs", h.account.SAMLACS)
	// OpenAPI docs (no auth — convenient for tooling)
	r.Get("/api/openapi.json", apidocs.Spec)
	r.Get("/api/docs", apidocs.UI)
	r.Get("/api/search/entities", h.explore.EntitySearch)
	// Discover (no auth — public listing)
	r.Get("/api/discover", h.explore.Discover)
	// Round 23: public OSS browsing
	r.Get("/api/topics/popular", h.explore.PopularTopics)
	r.Get("/api/topics/{topic}", h.explore.ReposByTopic)
	r.Get("/api/activity/global", h.explore.GlobalActivity)
	// Round 23: package registries (mounted at root because docker hard-codes /v2)
	if h.Registry != nil {
		h.packages.WireRoutes(r, h.Registry)
	}
	// MCP server endpoint (auth optional; enforced per-tool by checking canRead)
	r.Post("/api/mcp/v1", h.explore.HandleMCP)

	// CI artifact upload (job token auth, called by running jobs).
	r.Put("/api/ci/artifacts/{name}", h.pipelines.CIArtifactUpload)
	r.Put("/api/ci/dependency-report", h.pipelines.UploadDependencyReport)
	r.Put("/api/ci/sast-report", h.pipelines.UploadSASTReport)
	r.Get("/api/ci/artifacts/download/{id}", h.pipelines.ArtifactDownload)
	r.Get("/api/ci/artifacts/download/by-name/{name}", h.pipelines.ArtifactDownloadByName)

	// CI cache downloads check the requesting user's current repository access.
	r.Get("/api/ci/cache/download/{id}", h.pipelines.CacheDownload)
	r.Post("/api/ci/workflow-cache/lookup", h.pipelines.LookupWorkflowCache)
	r.Put("/api/ci/workflow-cache", h.pipelines.UploadWorkflowCache)
	r.Get("/api/ci/workflow-cache/{id}", h.pipelines.DownloadWorkflowCache)

	// Runner protocol. All endpoints authenticate via the Bearer "forged_runner_*"
	// token (csrf.go already exempts Bearer requests). Mounted on the public
	// router so runner agents don't need a session cookie. The log + status
	// callbacks additionally require the per-job token issued at /claim time.
	r.Post("/api/runners/heartbeat", h.pipelines.RunnerHeartbeat)
	r.Post("/api/runners/claim", h.pipelines.RunnerClaim)
	r.Get("/api/runners/jobs/{id}/source", h.pipelines.RunnerSource)
	r.Get("/api/runners/jobs/{id}/workflow", h.pipelines.RunnerWorkflow)
	r.Get("/api/runners/jobs/{id}/variables", h.pipelines.RunnerVariables)
	r.Post("/api/runners/jobs/{id}/log", h.pipelines.RunnerJobLog)
	r.Post("/api/runners/jobs/{id}/status", h.pipelines.RunnerJobStatus)

	// Asset download (public-ish; respects repo perms inline)
	r.Get("/{owner}/{name}/releases/download/{tag}/{filename}", h.repos.DownloadAsset)

	// Source archive download — the URL pnpm / npm / yarn point at when you
	// write `"foo": "https://<host>/<owner>/<repo>/tar.gz/<sha>"` in
	// package.json. GitHub's `/archive/<ref>.<ext>` AND codeload.github.com's
	// `/tar.gz/<ref>` shapes are both routed here so a drop-in migration from
	// GH only needs to change the host portion of the URL.
	r.Get("/{owner}/{name}/archive/{spec}", h.gitHTTP.ArchiveGithubStyle)
	r.Get(`/{owner}/{name}/{type:tar\.gz|tarball|zipball}/{ref}`, h.gitHTTP.ArchiveCodeloadStyle)

	r.Route("/api", func(r chi.Router) {
		// public
		r.Post("/auth/login", h.account.Login)
		r.Post("/auth/login/totp", h.account.LoginTOTP)
		r.Get("/auth/passkeys", h.account.PasskeysAvailable)
		r.Post("/auth/passkeys/login/begin", h.account.BeginPasskeyLogin)
		r.Post("/auth/passkeys/login/finish", h.account.FinishPasskeyLogin)
		r.Post("/auth/logout", h.account.Logout)
		r.Get("/auth/me", h.account.Me)
		r.Post("/auth/forgot-password", h.account.ForgotPassword)
		r.Post("/auth/reset-password", h.account.ResetPassword)
		r.Post("/auth/verify-email", h.account.ConfirmEmailVerify)
		r.Get("/users/{username}", h.explore.UserProfile)
		r.Get("/search", h.explore.Search)

		// PUBLIC-REPO READS — these endpoints serve public repos to anonymous
		// callers (matches GitHub/GitLab; a public repo's web page must not
		// require login). Each handler calls h.LoadRepo (httpx), which checks
		// repo.IsPrivate and returns 401 only when the repo is private + the
		// caller is anonymous. Private repos stay fully protected.
		//
		// Rule of thumb when adding routes: if the endpoint reads data that
		// must appear on a logged-out user's view of a public repo, register
		// it here. Writes + private operations stay in the RequireUser group
		// below.
		r.Get("/repos/{owner}/{name}", h.repos.GetRepo)
		r.Get("/repos/{owner}/{name}/branches", h.repos.ListBranches)
		r.Get("/repos/{owner}/{name}/merge-queue", h.pulls.MergeQueue)
		r.Get("/repos/{owner}/{name}/commits", h.repos.ListCommits)
		r.Get("/repos/{owner}/{name}/commits/{hash}", h.repos.CommitDetail)
		r.Get("/repos/{owner}/{name}/compare", h.repos.Compare)
		r.Get("/repos/{owner}/{name}/tree/{ref}/*", h.repos.Tree)
		r.Get("/repos/{owner}/{name}/blob/{ref}/*", h.repos.Blob)
		r.Get("/repos/{owner}/{name}/history/{ref}/*", h.repos.FileHistory)
		r.Get("/repos/{owner}/{name}/blame/{ref}/*", h.repos.Blame)
		r.Get("/repos/{owner}/{name}/languages", h.repos.LanguageStats)
		r.Get("/repos/{owner}/{name}/tags", h.repos.ListTags)
		r.Get("/repos/{owner}/{name}/releases", h.repos.ListReleases)
		r.Get("/repos/{owner}/{name}/releases/{tag}", h.repos.GetRelease)
		r.Get("/repos/{owner}/{name}/topics", h.repos.ListRepoTopics)
		r.Get("/repos/{owner}/{name}/license", h.repos.GetRepoLicense)
		r.Get("/repos/{owner}/{name}/contributors", h.repos.ListContributors)
		r.Get("/repos/{owner}/{name}/templates/issue", h.repos.ListIssueTemplates)
		r.Get("/repos/{owner}/{name}/templates/pr", h.repos.GetPRTemplate)
		r.Get("/repos/{owner}/{name}/activity", h.repos.RepoActivity)
		// Issues + PRs on public repos are visible without login (mirrors GH/GL).
		r.Get("/repos/{owner}/{name}/prs", h.pulls.ListPRs)
		r.Get("/repos/{owner}/{name}/prs/{number}", h.pulls.GetPR)
		r.Get("/repos/{owner}/{name}/prs/{number}/diff", h.pulls.GetPRDiff)
		r.Get("/repos/{owner}/{name}/prs/{number}/comments", h.pulls.ListPRComments)
		r.Get("/repos/{owner}/{name}/pulls", h.pulls.ListPRs)
		r.Get("/repos/{owner}/{name}/pulls/{number}", h.pulls.GetPR)
		r.Get("/repos/{owner}/{name}/pulls/{number}/diff", h.pulls.GetPRDiff)
		r.Get("/repos/{owner}/{name}/pulls/{number}/comments", h.pulls.ListPRComments)
		r.Get("/repos/{owner}/{name}/issues", h.issues.ListIssues)
		r.Get("/repos/{owner}/{name}/issues/{number}", h.issues.GetIssue)
		r.Get("/repos/{owner}/{name}/issues/{number}/comments", h.issues.ListIssueComments)
		r.Get("/repos/{owner}/{name}/labels", h.issues.ListLabels)
		r.Get("/repos/{owner}/{name}/milestones", h.issues.ListMilestones)
		r.Get("/repos/{owner}/{name}/prs/{number}/reviews", h.pulls.ListReviewComments)
		r.Get("/repos/{owner}/{name}/pulls/{number}/reviews", h.pulls.ListReviewComments)
		r.Get("/repos/{owner}/{name}/prs/{number}/reviews/list", h.pulls.ListReviews)
		r.Get("/repos/{owner}/{name}/pulls/{number}/reviews/list", h.pulls.ListReviews)

		r.Group(func(r chi.Router) {
			r.Use(auth.RequireUser)

			// repo CRUD
			r.Get("/repos", h.repos.ListRepos)
			r.Post("/repos", h.repos.CreateRepo)
			r.Patch("/repos/{owner}/{name}", h.repos.UpdateRepo)
			r.Delete("/repos/{owner}/{name}", h.repos.DeleteRepo)
			r.Get("/catalog", h.repos.ListServiceCatalog)
			r.Get("/repos/{owner}/{name}/catalog", h.repos.GetRepoServiceCatalog)
			r.Put("/repos/{owner}/{name}/catalog", h.repos.SetRepoServiceCatalog)
			r.Delete("/repos/{owner}/{name}/catalog", h.repos.SetRepoServiceCatalog)
			r.Post("/repos/{owner}/{name}/catalog/bootstrap", h.repos.BootstrapRepoServiceCatalog)

			// collaborators
			r.Get("/repos/{owner}/{name}/collaborators", h.repos.ListCollaborators)
			r.Post("/repos/{owner}/{name}/collaborators", h.repos.AddCollaborator)
			r.Delete("/repos/{owner}/{name}/collaborators/{user_id}", h.repos.RemoveCollaborator)

			// pull requests (writes; reads are public — see top of /api block).
			r.Post("/repos/{owner}/{name}/prs", h.pulls.CreatePR)
			r.Post("/repos/{owner}/{name}/prs/{number}/comments", h.pulls.AddPRComment)
			r.Post("/repos/{owner}/{name}/prs/{number}/action", h.pulls.PRAction)
			r.Post("/repos/{owner}/{name}/pulls", h.pulls.CreatePR)
			r.Post("/repos/{owner}/{name}/pulls/{number}/comments", h.pulls.AddPRComment)
			r.Post("/repos/{owner}/{name}/pulls/{number}/action", h.pulls.PRAction)

			// issues (writes; reads are public)
			r.Post("/repos/{owner}/{name}/issues", h.issues.CreateIssue)
			r.Post("/repos/{owner}/{name}/issues/{number}/comments", h.issues.AddIssueComment)
			r.Post("/repos/{owner}/{name}/issues/{number}/action", h.issues.IssueAction)

			// webhooks. Both /webhooks and /hooks (GitHub-compat) are accepted.
			r.Get("/repos/{owner}/{name}/webhooks", h.repos.ListWebhooks)
			r.Post("/repos/{owner}/{name}/webhooks", h.repos.CreateWebhook)
			r.Delete("/repos/{owner}/{name}/webhooks/{id}", h.repos.DeleteWebhook)
			r.Get("/repos/{owner}/{name}/hooks", h.repos.ListWebhooks)
			r.Post("/repos/{owner}/{name}/hooks", h.repos.CreateWebhook)
			r.Delete("/repos/{owner}/{name}/hooks/{id}", h.repos.DeleteWebhook)

			// CI
			r.Get("/repos/{owner}/{name}/pipelines", h.pipelines.ListPipelines)
			r.Get("/repos/{owner}/{name}/pipelines/{id}", h.pipelines.GetPipeline)
			r.Post("/repos/{owner}/{name}/pipelines/{id}/cancel", h.pipelines.CancelPipeline)
			r.Post("/repos/{owner}/{name}/pipelines/{id}/retry", h.pipelines.RetryPipeline)
			r.Get("/repos/{owner}/{name}/pipelines/{id}/artifacts", h.pipelines.ListArtifacts)
			r.Get("/repos/{owner}/{name}/pipelines/{id}/dependency-reports", h.pipelines.ListDependencyReports)
			r.Get("/repos/{owner}/{name}/pipelines/{id}/dependency-reports/{job_id}", h.pipelines.GetDependencyReport)
			r.Get("/repos/{owner}/{name}/pipelines/{id}/sast-reports", h.pipelines.ListSASTReports)
			r.Get("/repos/{owner}/{name}/pipelines/{id}/sast-reports/{job_id}", h.pipelines.GetSASTReport)
			r.Get("/repos/{owner}/{name}/jobs/{job_id}/logs", h.pipelines.JobLogs)
			r.Get("/repos/{owner}/{name}/jobs/{job_id}/logs/stream", h.pipelines.JobLogsStream)

			// branch protection
			r.Get("/repos/{owner}/{name}/protections", h.repos.ListProtections)
			r.Post("/repos/{owner}/{name}/protections", h.repos.CreateProtection)
			r.Delete("/repos/{owner}/{name}/protections/{id}", h.repos.DeleteProtection)
			r.Get("/repos/{owner}/{name}/tag-protections", h.repos.ListTagProtections)
			r.Post("/repos/{owner}/{name}/tag-protections", h.repos.UpsertTagProtection)
			r.Delete("/repos/{owner}/{name}/tag-protections/{id}", h.repos.DeleteTagProtection)
			r.Get("/repos/{owner}/{name}/push-mirrors", h.repos.ListPushMirrors)
			r.Post("/repos/{owner}/{name}/push-mirrors", h.repos.CreatePushMirror)
			r.Patch("/repos/{owner}/{name}/push-mirrors/{mirror_id}", h.repos.ChangePushMirror)
			r.Delete("/repos/{owner}/{name}/push-mirrors/{mirror_id}", h.repos.ChangePushMirror)
			r.Post("/repos/{owner}/{name}/push-mirrors/{mirror_id}/sync", h.repos.RequestPushMirrorSync)
			r.Get("/repos/{owner}/{name}/secret-protection", h.repos.SecretProtection)
			r.Put("/repos/{owner}/{name}/secret-protection", h.repos.ConfigureSecretProtection)
			r.Post("/repos/{owner}/{name}/secret-protection/scan", h.repos.ScanRepositorySecrets)
			r.Get("/repos/{owner}/{name}/secret-protection/scan", h.repos.GetSecretHistory)
			r.Post("/repos/{owner}/{name}/tags", h.repos.CreateTag)
			r.Delete("/repos/{owner}/{name}/tags", h.repos.DeleteTag)

			// PR review (inline) comments — writes only; listing is public above.
			r.Post("/repos/{owner}/{name}/prs/{number}/reviews", h.pulls.AddReviewComment)
			r.Post("/repos/{owner}/{name}/prs/{number}/reviews/{id}/apply", h.pulls.ApplySuggestion)

			// Batch review: one submit groups a verdict + body + N inline
			// comments under a single pr_reviews row. (Added in migration
			// 0020.) Listing is public above; submit needs auth.
			r.Post("/repos/{owner}/{name}/prs/{number}/reviews/submit", h.pulls.SubmitReview)
			r.Post("/repos/{owner}/{name}/pulls/{number}/reviews/submit", h.pulls.SubmitReview)

			// Thread resolve / unresolve. The "Resolve conversation" /
			// "Unresolve" buttons. Body: {file, line}.
			r.Post("/repos/{owner}/{name}/prs/{number}/threads/resolve", h.pulls.ResolveThread)
			r.Post("/repos/{owner}/{name}/prs/{number}/threads/unresolve", h.pulls.UnresolveThread)
			r.Post("/repos/{owner}/{name}/pulls/{number}/threads/resolve", h.pulls.ResolveThread)
			r.Post("/repos/{owner}/{name}/pulls/{number}/threads/unresolve", h.pulls.UnresolveThread)

			// Dismiss a reviewer's verdict (requires write access).
			r.Delete("/repos/{owner}/{name}/prs/{number}/reviewers/{user_id}/verdict", h.pulls.DismissReview)
			r.Delete("/repos/{owner}/{name}/pulls/{number}/reviewers/{user_id}/verdict", h.pulls.DismissReview)

			// tags + releases (writes; reads are public)
			r.Post("/repos/{owner}/{name}/releases", h.repos.CreateRelease)
			r.Patch("/repos/{owner}/{name}/releases/{tag}", h.repos.UpdateRelease)
			r.Delete("/repos/{owner}/{name}/releases/{tag}", h.repos.DeleteRelease)
			r.Put("/repos/{owner}/{name}/releases/{tag}/assets/{filename}", h.repos.UploadAsset)

			// stars + archive (writes; activity feed is public)
			r.Get("/repos/{owner}/{name}/star", h.repos.StarStatus)
			r.Post("/repos/{owner}/{name}/star", h.repos.Star)
			r.Delete("/repos/{owner}/{name}/star", h.repos.Unstar)
			r.Post("/repos/{owner}/{name}/archive", h.repos.Archive)

			// fork
			r.Post("/repos/{owner}/{name}/fork", h.repos.Fork)

			// wiki
			r.Get("/repos/{owner}/{name}/wiki/pages", h.repos.ListWikiPages)
			r.Get("/repos/{owner}/{name}/wiki/pages/{page}", h.repos.GetWikiPage)
			r.Put("/repos/{owner}/{name}/wiki/pages/{page}", h.repos.WriteWikiPage)
			r.Delete("/repos/{owner}/{name}/wiki/pages/{page}", h.repos.DeleteWikiPage)

			// workflow_dispatch
			r.Post("/repos/{owner}/{name}/pipelines/dispatch", h.pipelines.WorkflowDispatch)

			// admin
			r.Get("/admin/users", h.admin.AdminUsers)
			r.Post("/admin/users", h.admin.AdminCreateUser)
			r.Delete("/admin/users/{username}", h.admin.AdminDeleteUser)
			// R17: admin per-user ops
			r.Post("/admin/users/{username}/reset-password", h.admin.AdminResetPassword)
			r.Post("/admin/users/{username}/admin", h.admin.AdminToggleAdmin)
			r.Post("/admin/users/{username}/disable-totp", h.admin.AdminDisableTOTP)
			r.Delete("/admin/users/{username}/passkeys", h.admin.AdminRevokePasskeys)
			// User autocomplete (any signed-in user)
			r.Get("/users/search", h.explore.UserSearch)
			// AI codebase Q&A (read perms checked per-repo)
			r.Post("/repos/{owner}/{name}/ai/ask", h.aiAPI.RepoAsk)
			r.Post("/repos/{owner}/{name}/ai/ask/stream", h.aiAPI.RepoAskStream)
			r.Post("/repos/{owner}/{name}/init-workflow", h.aiAPI.InitWorkflow)
			r.Get("/admin/site-settings", h.admin.AdminSiteSettings)
			r.Patch("/admin/site-settings", h.admin.AdminSiteSettings)
			r.Get("/admin/repos", h.admin.AdminRepos)
			r.Get("/admin/activity", h.admin.AdminActivity)
			// SSO admin (runtime CRUD of SAML/OIDC providers — no restart)
			r.Get("/admin/sso/providers", h.admin.ListSSOProviders)
			r.Post("/admin/sso/providers", h.admin.CreateSSOProvider)
			r.Delete("/admin/sso/providers/{kind}/{name}", h.admin.DeleteSSOProvider)
			// Threshold alerts (queue jam, disk full, push failures, ...)
			r.Get("/admin/alerts", h.admin.ListAlerts)
			r.Post("/admin/alerts", h.admin.UpsertAlert)
			r.Delete("/admin/alerts/{id}", h.admin.DeleteAlert)
			r.Post("/admin/alerts/{id}/test", h.admin.TestAlert)

			// account settings
			r.Patch("/account", h.account.UpdateAccount)
			r.Post("/account/password", h.account.ChangePassword)
			r.Post("/account/delete", h.account.DeleteAccount)
			r.Get("/account/totp", h.account.TOTPStatus)
			r.Post("/account/totp/enroll", h.account.TOTPEnroll)
			r.Post("/account/totp/verify", h.account.TOTPVerify)
			r.Post("/account/totp/disable", h.account.TOTPDisable)
			r.Get("/account/passkeys", h.account.ListPasskeys)
			r.Post("/account/passkeys/register/begin", h.account.BeginPasskeyRegistration)
			r.Post("/account/passkeys/register/finish", h.account.FinishPasskeyRegistration)
			r.Delete("/account/passkeys/{passkey_id}", h.account.DeletePasskey)
			r.Get("/account/identities", h.account.ListIdentities)
			r.Post("/account/identities/{kind}/{name}/begin", h.account.BeginIdentityLink)
			r.Post("/account/identities/preview", h.account.PreviewIdentityLink)
			r.Post("/account/identities/confirm", h.account.ConfirmIdentityLink)
			r.Delete("/account/identities/{identity_id}", h.account.UnlinkIdentity)
			r.Get("/account/gpg-keys", h.account.ListGPGKeys)
			r.Post("/account/gpg-keys", h.account.AddGPGKey)
			r.Delete("/account/gpg-keys/{id}", h.account.DeleteGPGKey)

			// R11: account recovery
			r.Post("/account/email/send-verification", h.account.SendEmailVerify)
			r.Post("/account/totp/recovery-codes", h.account.GenerateRecoveryCodes)
			r.Get("/account/totp/recovery-codes", h.account.RecoveryCodeStatus)
			r.Get("/account/sessions", h.account.ListSessions)
			r.Get("/account/login-history", h.account.ListMyLoginHistory)
			r.Get("/account/notif-prefs", h.notifications.GetNotifPrefs)
			r.Put("/account/notif-prefs", h.notifications.SetNotifPrefs)
			// Org policies
			r.Get("/orgs/{name}/policy", h.orgs.GetOrgPolicy)
			r.Put("/orgs/{name}/policy", h.orgs.UpdateOrgPolicy)
			r.Get("/orgs/{name}/ci-capacity", h.orgs.GetCICapacity)
			r.Put("/orgs/{name}/ci-capacity", h.orgs.UpdateCICapacity)
			r.Get("/orgs/{name}/storage", h.orgs.GetStorageUsage)
			r.Put("/orgs/{name}/storage", h.orgs.UpdateStorageQuota)
			r.Get("/orgs/{name}/usage", h.orgs.GetUsageHistory)
			// Audit sinks (admin)
			r.Get("/admin/audit-sinks", h.admin.ListAuditSinks)
			r.Post("/admin/audit-sinks", h.admin.CreateAuditSink)
			r.Put("/admin/audit-sinks/{id}", h.admin.UpdateAuditSink)
			r.Delete("/admin/audit-sinks/{id}", h.admin.DeleteAuditSink)
			// Site-wide 2FA
			r.Put("/admin/site/require-2fa", h.admin.Set2FAGlobal)
			r.Delete("/account/sessions/{prefix}", h.account.RevokeSession)
			r.Post("/account/sessions/revoke-others", h.account.RevokeOtherSessions)

			// R11: webhook deliveries history
			r.Get("/repos/{owner}/{name}/webhooks/{id}/deliveries", h.repos.ListDeliveries)

			// PR draft toggle
			r.Post("/repos/{owner}/{name}/prs/{number}/draft", h.pulls.PRSetDraft)

			// commit signature verification (public — read-only metadata)
			r.Get("/repos/{owner}/{name}/commits/{hash}/verify", h.repos.VerifyCommit)

			// admin: maintenance mode (GET status, POST toggle)
			r.Get("/admin/maintenance", h.admin.Maintenance)
			r.Post("/admin/maintenance", h.admin.Maintenance)
			r.Get("/admin/audit.csv", h.admin.AuditExport)

			// admin: system console (Round 9)
			r.Get("/admin/system/stats", h.admin.SystemStats)
			r.Get("/admin/system/storage", h.admin.SystemStorage)
			r.Get("/admin/system/queues", h.admin.SystemQueues)
			r.Get("/admin/system/services", h.admin.SystemServices)
			r.Get("/admin/system/logs", h.admin.SystemLogs)
			r.Get("/admin/system/config", h.admin.SystemConfig)
			// R16: admin sanity tests + empty-repo onboarding init
			r.Post("/admin/test-smtp", h.admin.TestSMTP)
			r.Post("/admin/test-ai", h.admin.TestAI)
			r.Get("/repos/{owner}/{name}/empty-state", h.repos.RepoEmptyState)
			r.Get("/repos/{owner}/{name}/clone-urls", h.repos.GetCloneURLs)
			r.Get("/repos/{owner}/{name}/insights", h.repos.RepoInsights)

			// Round 29: Environments + Deployments
			r.Get("/repos/{owner}/{name}/environments", h.pipelines.ListEnvironments)
			r.Post("/repos/{owner}/{name}/environments", h.pipelines.CreateOrUpdateEnvironment)
			r.Delete("/repos/{owner}/{name}/environments/{env}", h.pipelines.DeleteEnvironment)
			r.Post("/repos/{owner}/{name}/environments/{env}/deployments", h.pipelines.CreateDeployment)
			r.Get("/repos/{owner}/{name}/deployments", h.pipelines.ListDeployments)
			r.Patch("/repos/{owner}/{name}/deployments/{id}", h.pipelines.UpdateDeployment)
			r.Post("/repos/{owner}/{name}/deployments/{id}/approve", h.pipelines.ApproveDeployment)
			r.Post("/repos/{owner}/{name}/deployments/{id}/reject", h.pipelines.RejectDeployment)
			r.Get("/repos/{owner}/{name}/deployments/{id}/delivery", h.pipelines.ObserveDelivery)
			r.Post("/repos/{owner}/{name}/deployments/{id}/sync", h.pipelines.SyncDelivery)

			// Runner registration / listing / deletion. Permission checks live
			// in each handler. The heartbeat + claim endpoints are on the
			// public router above (Bearer auth, no session cookie).
			r.Post("/runners", h.pipelines.CreateRunner)
			r.Get("/runners", h.pipelines.ListRunners)
			r.Delete("/runners/{id}", h.pipelines.DeleteRunner)

			// CI cache lookup requires repository read access. Upload requires write access.
			r.Post("/repos/{owner}/{name}/ci/cache/lookup", h.pipelines.CacheLookup)
			r.Post("/repos/{owner}/{name}/ci/cache/upload", h.pipelines.CacheUpload)

			// AI-native endpoints (migration 0022).
			//   commit-msg-from-diff: takes base+head refs and computes the
			//     diff server-side (saves the client from sending the whole
			//     diff over HTTPS just to ask for a one-line commit message)
			//   search/semantic: embedding-based code search
			//   ai/reindex: kicks off a background indexer for the repo
			//   pipelines/{id}/diagnoses: list AI-generated job failure
			//     diagnoses (written by the engine auto-diagnose hook when
			//     FORGED_AI_AUTO_DIAGNOSE_FAILURES is on)
			r.Post("/repos/{owner}/{name}/ai/commit-msg-from-diff", h.aiAPI.AICommitMessageFromDiff)
			r.Post("/repos/{owner}/{name}/search/semantic", h.aiAPI.SemanticSearch)
			r.Post("/repos/{owner}/{name}/ai/reindex", h.aiAPI.Reindex)
			r.Get("/repos/{owner}/{name}/pipelines/{id}/diagnoses", h.aiAPI.ListPipelineDiagnoses)

			// Round 23: OSS-collab features (writes only; reads moved to the
			// public top-level block so anonymous visitors can see a public
			// repo's topics / license / contributors / templates without
			// signing in).
			r.Put("/repos/{owner}/{name}/topics", h.repos.SetRepoTopics)
			r.Post("/repos/{owner}/{name}/license/refresh", h.repos.RefreshRepoLicense)
			r.Post("/repos/{owner}/{name}/contributors/refresh", h.repos.RefreshContributors)
			r.Get("/repos/{owner}/{name}/fork-sources", h.pulls.ListForkSources)
			r.Post("/repos/{owner}/{name}/cross-fork-prs", h.pulls.CreateCrossForkPR)
			// Audit log (admin-only enforced inside the handler)
			r.Get("/admin/audit", h.admin.ListAuditEvents)

			// Round 24: storage admin (trash + dashboard + quotas)
			r.Get("/admin/storage", h.admin.StorageOverview)
			r.Get("/admin/trash", h.admin.ListTrash)
			r.Post("/admin/trash/{kind}/{id}/restore", h.admin.RestoreTrash)
			r.Put("/admin/users/{id}/quota", h.admin.SetUserQuota)
			r.Post("/admin/repos/{id}/health/clear", h.admin.ClearRepoHealth)
			r.Get("/account/quota", h.account.GetMyQuota)

			// Registry token management (per-user)
			r.Get("/registry/tokens", h.packages.ListRegistryTokens)
			r.Post("/registry/tokens", h.packages.CreateRegistryToken)
			r.Delete("/registry/tokens/{id}", h.packages.DeleteRegistryToken)
			// Package read API (web UI)
			r.Get("/packages", h.packages.ListPackages)
			r.Get("/packages/{owner}", h.packages.ListPackages)
			r.Get("/packages/{owner}/{registry}/{name}", h.packages.GetPackage)
			r.Post("/repos/{owner}/{name}/init", h.repos.InitRepoREADME)

			r.Get("/admin/system/backups", h.admin.SystemBackupList)
			r.Post("/admin/system/backups", h.admin.SystemBackupCreate)
			r.Get("/admin/system/backups/{file}/download", h.admin.SystemBackupDownload)
			r.Post("/admin/system/backups/prune", h.admin.SystemBackupPrune)
			r.Delete("/admin/system/backups/{file}", h.admin.SystemBackupDelete)

			// File edit / delete via web UI
			r.Put("/repos/{owner}/{name}/files", h.repos.FileEdit)
			r.Delete("/repos/{owner}/{name}/files", h.repos.FileDelete)

			// Reactions (polymorphic on comment kind)
			r.Get("/comments/pr/{id}/reactions", h.issues.ReactionRoute(store.ReactionPRComment))
			r.Post("/comments/pr/{id}/reactions", h.issues.ReactionRoute(store.ReactionPRComment))
			r.Delete("/comments/pr/{id}/reactions", h.issues.ReactionRoute(store.ReactionPRComment))
			r.Get("/comments/issue/{id}/reactions", h.issues.ReactionRoute(store.ReactionIssueComment))
			r.Post("/comments/issue/{id}/reactions", h.issues.ReactionRoute(store.ReactionIssueComment))
			r.Delete("/comments/issue/{id}/reactions", h.issues.ReactionRoute(store.ReactionIssueComment))
			r.Get("/comments/review/{id}/reactions", h.issues.ReactionRoute(store.ReactionReviewComment))
			r.Post("/comments/review/{id}/reactions", h.issues.ReactionRoute(store.ReactionReviewComment))
			r.Delete("/comments/review/{id}/reactions", h.issues.ReactionRoute(store.ReactionReviewComment))

			// GitHub / generic git URL import
			r.Post("/import", h.migrate.ImportStart)
			r.Get("/import/{id}", h.migrate.ImportStatus)
			r.Get("/imports", h.migrate.ImportList)

			// Bulk: enumerate every repo in a GitHub org / user account and
			// kick off N concurrent single-repo imports. Body schema +
			// per-item filtering documented in migrate/import_org.go.
			r.Post("/import-from-github", h.migrate.ImportFromGitHub)

			// Orgs
			r.Post("/orgs", h.orgs.CreateOrg)
			r.Get("/orgs/{name}", h.orgs.GetOrg)
			r.Patch("/orgs/{name}", h.orgs.UpdateOrg)
			r.Post("/orgs/{name}/members", h.orgs.AddOrgMember)
			r.Delete("/orgs/{name}/members/{username}", h.orgs.RemoveOrgMember)
			r.Get("/my/orgs", h.orgs.MyOrgs)

			// Repo transfer
			r.Post("/repos/{owner}/{name}/transfer", h.repos.TransferRepo)

			// Body reactions
			r.Get("/repos/{owner}/{name}/prs/{number}/reactions", h.issues.BodyReactionRoute("pr"))
			r.Post("/repos/{owner}/{name}/prs/{number}/reactions", h.issues.BodyReactionRoute("pr"))
			r.Delete("/repos/{owner}/{name}/prs/{number}/reactions", h.issues.BodyReactionRoute("pr"))
			r.Get("/repos/{owner}/{name}/issues/{number}/reactions", h.issues.BodyReactionRoute("issue"))
			r.Post("/repos/{owner}/{name}/issues/{number}/reactions", h.issues.BodyReactionRoute("issue"))
			r.Delete("/repos/{owner}/{name}/issues/{number}/reactions", h.issues.BodyReactionRoute("issue"))

			// Saved replies
			r.Get("/account/saved-replies", h.account.ListSavedReplies)
			r.Post("/account/saved-replies", h.account.CreateSavedReply)
			r.Delete("/account/saved-replies/{id}", h.account.DeleteSavedReply)

			// AI
			r.Get("/ai/status", h.aiAPI.AIStatus)
			r.Post("/repos/{owner}/{name}/prs/{number}/ai-review", h.aiAPI.AIReviewPR)
			r.Post("/repos/{owner}/{name}/prs/{number}/ai-nudge", h.aiAPI.AINudgePR)
			r.Post("/repos/{owner}/{name}/ai/risk-files", h.aiAPI.AIRiskFiles)
			// R19 streaming AI variants
			r.Post("/ai/commit-msg/stream", h.aiAPI.AICommitMsgStream)
			r.Post("/ai/explain/stream", h.aiAPI.AIExplainStream)
			r.Post("/repos/{owner}/{name}/pipelines/{id}/ai-diagnose/stream", h.aiAPI.AIDiagnoseStream)
			r.Post("/ai/explain", h.aiAPI.AIExplain)
			r.Post("/ai/commit-msg", h.aiAPI.AICommitMessage)
			r.Post("/repos/{owner}/{name}/pipelines/{id}/ai-diagnose", h.aiAPI.AIDiagnosePipeline)

			// Labels (writes; list moved to the public top-level block)
			r.Post("/repos/{owner}/{name}/labels", h.issues.CreateLabel)
			r.Delete("/repos/{owner}/{name}/labels/{id}", h.issues.DeleteLabel)
			r.Put("/repos/{owner}/{name}/issues/{number}/labels", h.issues.SetIssueLabels)
			r.Put("/repos/{owner}/{name}/prs/{number}/labels", h.issues.SetPRLabels)

			// Milestones (writes; list moved to public)
			r.Post("/repos/{owner}/{name}/milestones", h.issues.CreateMilestone)

			// Reviewers
			r.Get("/repos/{owner}/{name}/prs/{number}/reviewers", h.pulls.ListReviewers)
			r.Post("/repos/{owner}/{name}/prs/{number}/reviewers", h.pulls.RequestReviewer)
			r.Delete("/repos/{owner}/{name}/prs/{number}/reviewers/{user_id}", h.pulls.RemoveReviewer)
			r.Post("/repos/{owner}/{name}/prs/{number}/review-action", h.pulls.ReviewerAction)

			// Auto-merge (migration 0024): arm a PR so the engine merges it
			// the moment the next pipeline goes green + the merge gate is
			// satisfied. Disarms automatically on source-branch push.
			r.Put("/repos/{owner}/{name}/pulls/{number}/auto-merge", h.pulls.EnableAutoMerge)
			r.Delete("/repos/{owner}/{name}/pulls/{number}/auto-merge", h.pulls.DisableAutoMerge)
			r.Put("/repos/{owner}/{name}/prs/{number}/auto-merge", h.pulls.EnableAutoMerge)
			r.Delete("/repos/{owner}/{name}/prs/{number}/auto-merge", h.pulls.DisableAutoMerge)
			r.Put("/repos/{owner}/{name}/merge-queue", h.pulls.ConfigureMergeQueue)
			r.Put("/repos/{owner}/{name}/pulls/{number}/merge-queue", h.pulls.QueuePullRequest)
			r.Post("/repos/{owner}/{name}/pulls/{number}/refresh-fork", h.pulls.RefreshFork)
			r.Delete("/repos/{owner}/{name}/pulls/{number}/merge-queue", h.pulls.RemoveQueuedPullRequest)
			r.Put("/repos/{owner}/{name}/prs/{number}/merge-queue", h.pulls.QueuePullRequest)
			r.Delete("/repos/{owner}/{name}/prs/{number}/merge-queue", h.pulls.RemoveQueuedPullRequest)

			// Manual job trigger (workflow YAML `when: manual`): flip a job
			// out of manual_pending so the engine runs it. Used for gated
			// deploys.
			r.Post("/repos/{owner}/{name}/pipelines/{pipeline_id}/jobs/{job_id}/trigger", h.pipelines.TriggerManualJob)

			// Subgroups (migration 0027) — nested groups. chi can't handle
			// wildcards in the middle of a path (the slashes in
			// "novel-isr/front" would confuse routing), so the group's
			// hierarchical path is passed as a body field on POST and a
			// query param on GET.
			r.Post("/groups/subgroups", h.orgs.CreateSubgroup)
			r.Get("/groups/subgroups", h.orgs.ListSubgroups)
			r.Get("/groups/by-path", h.orgs.ResolveGroupByPath)
			r.Get("/groups/secret-protection", h.orgs.GroupSecretProtection)
			r.Put("/groups/secret-protection", h.orgs.GroupSecretProtection)
			r.Get("/groups/merge-approvals", h.orgs.MergeApprovals)
			r.Put("/groups/merge-approvals", h.orgs.MergeApprovals)

			// Issue boards (migration 0026) — repo-scoped kanban on top of
			// existing issues + labels.
			r.Get("/repos/{owner}/{name}/boards", h.issues.ListIssueBoards)
			r.Post("/repos/{owner}/{name}/boards", h.issues.CreateIssueBoard)
			r.Get("/repos/{owner}/{name}/boards/{board_id}", h.issues.GetIssueBoard)
			r.Delete("/repos/{owner}/{name}/boards/{board_id}", h.issues.DeleteIssueBoard)
			r.Post("/repos/{owner}/{name}/boards/{board_id}/columns", h.issues.AddBoardColumn)
			r.Delete("/repos/{owner}/{name}/boards/{board_id}/columns/{col_id}", h.issues.DeleteBoardColumn)
			r.Post("/repos/{owner}/{name}/boards/{board_id}/cards", h.issues.PlaceCard)
			r.Delete("/repos/{owner}/{name}/boards/{board_id}/cards/{issue_id}", h.issues.RemoveCard)

			// CI secrets
			r.Get("/repos/{owner}/{name}/secrets", h.pipelines.ListSecrets)
			r.Put("/repos/{owner}/{name}/secrets", h.pipelines.PutSecret)
			r.Delete("/repos/{owner}/{name}/secrets/{secret_name}", h.pipelines.DeleteSecret)

			// Watch + Notifications
			r.Get("/repos/{owner}/{name}/watch", h.notifications.WatchStatus)
			r.Post("/repos/{owner}/{name}/watch", h.notifications.Watch)
			r.Delete("/repos/{owner}/{name}/watch", h.notifications.Unwatch)
			r.Get("/notifications", h.notifications.ListNotifications)
			r.Get("/notifications/unread-count", h.notifications.UnreadCount)
			r.Post("/notifications/{id}/read", h.notifications.MarkRead)
			r.Post("/notifications/read-all", h.notifications.MarkAllRead)

			// user-scoped
			r.Get("/user/keys", h.account.ListKeys)
			r.Post("/user/keys", h.account.AddKey)
			r.Delete("/user/keys/{id}", h.account.DeleteKey)

			r.Get("/user/tokens", h.account.ListTokens)
			r.Post("/user/tokens", h.account.CreateToken)
			r.Delete("/user/tokens/{id}", h.account.DeleteToken)
		})
	})

	// Smart-HTTP git protocol
	r.Get("/{owner}/{name}.git/info/refs", h.gitHTTP.GitInfoRefs)
	r.Post("/{owner}/{name}.git/git-upload-pack", h.gitHTTP.GitUploadPack)
	r.Post("/{owner}/{name}.git/git-receive-pack", h.gitHTTP.GitReceivePack)

	// Git LFS (migration 0025). All three routes auth via Basic (PAT) like
	// the rest of smart-http; csrf.go's smart-http path-prefix already
	// exempts /<owner>/<name>.git/.
	r.Post("/{owner}/{name}.git/info/lfs/objects/batch", h.gitHTTP.LFSBatch)
	r.Put("/{owner}/{name}.git/info/lfs/objects/{oid}", h.gitHTTP.LFSUpload)
	r.Get("/{owner}/{name}.git/info/lfs/objects/{oid}", h.gitHTTP.LFSDownload)

	// Static frontend (SPA)
	r.Get("/*", web.Handler())

	return r
}
