package main

import (
	"context"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"os"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/ai"
	"github.com/fengwenxuan/forged/internal/argocd"
	"github.com/fengwenxuan/forged/internal/auditsink"
	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/backup"
	"github.com/fengwenxuan/forged/internal/ci"
	"github.com/fengwenxuan/forged/internal/config"
	"github.com/fengwenxuan/forged/internal/depreport"
	"github.com/fengwenxuan/forged/internal/email"
	"github.com/fengwenxuan/forged/internal/events"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	httpsrv "github.com/fengwenxuan/forged/internal/http"
	"github.com/fengwenxuan/forged/internal/ldap"
	"github.com/fengwenxuan/forged/internal/mirror"
	"github.com/fengwenxuan/forged/internal/notify"
	"github.com/fengwenxuan/forged/internal/objectstore"
	"github.com/fengwenxuan/forged/internal/oidc"
	otelpkg "github.com/fengwenxuan/forged/internal/otel"
	"github.com/fengwenxuan/forged/internal/registry"
	"github.com/fengwenxuan/forged/internal/samlauth"
	"github.com/fengwenxuan/forged/internal/ssh"
	"github.com/fengwenxuan/forged/internal/storage"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/version"
)

func runServers(ctx context.Context, cfg *config.Config, st *store.Store) error {
	var dependencyRescanner *depreport.OSVClient
	if cfg.OSVRescanURL != "" {
		client, err := depreport.NewOSVClient(cfg.OSVRescanURL)
		if err != nil {
			return fmt.Errorf("FORGED_OSV_RESCAN_URL: %w", err)
		}
		dependencyRescanner = client
	}
	mirrorPolicy, err := mirror.NewPolicy(cfg.PushMirrorOrigins)
	if err != nil {
		return fmt.Errorf("FORGED_PUSH_MIRROR_ORIGINS: %w", err)
	}
	if cfg.S3Bucket != "" && !cfg.CIRequireExternalRunner {
		return errors.New("shared object storage requires FORGED_CI_REQUIRE_EXTERNAL_RUNNER=1 to isolate the server's storage credentials")
	}
	objects, err := objectstore.NewS3(ctx, objectStorageConfig(cfg))
	if err != nil {
		return err
	}
	argoCD, err := argocd.NewFromEnv()
	if err != nil {
		return err
	}
	if argoCD != nil && !cfg.CIRequireExternalRunner {
		return errors.New("Argo CD integration requires FORGED_CI_REQUIRE_EXTERNAL_RUNNER=1 to isolate the server token from CI jobs")
	}
	// Round 30: optional OpenTelemetry tracing.
	otelShutdown, err := otelpkg.Setup(ctx, version.Version)
	if err != nil {
		slog.Warn("OpenTelemetry setup failed", "err", err)
	} else if otelShutdown != nil {
		defer func() {
			shutdownCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
			defer cancel()
			_ = otelShutdown(shutdownCtx)
		}()
	}

	authSvc := auth.New(st)
	// Optional LDAP fallback.
	if cfg.LDAPURL != "" {
		rootCAs, err := cfg.LDAPRootCAs()
		if err != nil {
			return err
		}
		authSvc.SetLDAP(ldap.Config{
			URL: cfg.LDAPURL, BindDN: cfg.LDAPBindDN, BindPassword: cfg.LDAPBindPassword,
			UserSearchBase: cfg.LDAPUserSearchBase, UserFilter: cfg.LDAPUserFilter,
			EmailAttr: cfg.LDAPEmailAttr, NameAttr: cfg.LDAPNameAttr, UsernameAttr: cfg.LDAPUsernameAttr,
			StartTLS: cfg.LDAPStartTLS, InsecureSkipTLSVerify: cfg.LDAPInsecureSkipTLSVerify,
			RootCAs: rootCAs,
		})
		slog.Info("LDAP enabled", "url", cfg.LDAPURL, "search_base", cfg.LDAPUserSearchBase,
			"ca_file", cfg.LDAPCAFile)
	}

	// Optional OIDC providers.
	oidcReg := oidc.NewRegistry()
	for _, name := range cfg.OIDCProviders {
		issuer, clientID, clientSecret, display := cfg.OIDCProviderEnv(name)
		if issuer == "" || clientID == "" {
			slog.Warn("OIDC provider missing config (skipped)", "name", name)
			continue
		}
		p, err := oidc.New(oidc.ProviderConfig{
			Name: name, DisplayName: display,
			Issuer: issuer, ClientID: clientID, ClientSecret: clientSecret,
		})
		if err != nil {
			slog.Warn("OIDC provider failed to load", "name", name, "err", err)
			continue
		}
		oidcReg.Register(p)
		slog.Info("OIDC provider registered", "name", name, "issuer", issuer)
	}

	// Optional SAML 2.0 SP providers.
	samlReg := samlauth.NewRegistry()
	for _, name := range cfg.SAMLProviders {
		mdURL, mdXML, entityID, display, certPath, keyPath := cfg.SAMLProviderEnv(name)
		if mdURL == "" && mdXML == "" {
			slog.Warn("SAML provider missing IdP metadata (skipped)", "name", name)
			continue
		}
		if certPath == "" || keyPath == "" {
			slog.Warn("SAML provider missing CERT_PATH/KEY_PATH (skipped)", "name", name)
			continue
		}
		certPEM, err := os.ReadFile(certPath)
		if err != nil {
			slog.Warn("SAML cert read failed", "name", name, "err", err)
			continue
		}
		keyPEM, err := os.ReadFile(keyPath)
		if err != nil {
			slog.Warn("SAML key read failed", "name", name, "err", err)
			continue
		}
		p, err := samlauth.New(samlauth.ProviderConfig{
			Name: name, DisplayName: display, EntityID: entityID,
			IdPMetadataURL: mdURL, IdPMetadataXML: mdXML,
			SPCertPEM: string(certPEM), SPKeyPEM: string(keyPEM),
			PublicURL: cfg.PublicURL,
		}, st)
		if err != nil {
			slog.Warn("SAML provider failed to load", "name", name, "err", err)
			continue
		}
		samlReg.Register(p)
		slog.Info("SAML provider registered", "name", name)
	}

	emitter := events.New(st)
	emitter.StartDispatcher(ctx)
	defer emitter.Stop()
	gitSvc := gitsvc.New(cfg.ReposDir())
	if err := gitsvc.CheckReceiveGit(); err != nil {
		return err
	}
	executable, err := os.Executable()
	if err != nil {
		return fmt.Errorf("locate push journal executable: %w", err)
	}
	pushJournal, err := gitsvc.NewPushJournal(cfg.ReposDir(), executable)
	if err != nil {
		return fmt.Errorf("open push journal: %w", err)
	}

	// Internal token used between forged and its own git pre-receive hooks.
	internalToken, err := cfg.LoadOrCreateInternalToken()
	if err != nil {
		return fmt.Errorf("internal token: %w", err)
	}
	internalURL := internalURLFromAddr(cfg.HTTPAddr)

	// Refresh pre-receive hooks on every existing repo so policy changes apply.
	if err := refreshAllHooks(ctx, st, gitSvc); err != nil {
		slog.Warn("hook refresh", "err", err)
	}

	secretKey := store.DeriveSecretKey(internalToken)

	snapshot := backup.Snapshotter{DataDir: cfg.DataDir, BackupsDir: cfg.BackupsDir(), Passphrase: cfg.BackupPassphrase, Postgres: cfg.UsesPostgres()}
	if !snapshot.Postgres {
		snapshot.SQLitePath = cfg.DBPath()
	} else if cfg.BackupPostgresDump {
		snapshot.DumpPostgres = func(ctx context.Context, dst io.Writer) error { return runPGDump(ctx, cfg, dst, "") }
	}
	if cfg.BackupPassphrase != "" {
		slog.Info("backup encryption enabled (AES-GCM via Argon2id)")
	}

	// Build the AI provider first so the CI engine can call into it via the
	// OnJobFailure hook (auto-diagnose-on-failure, gated by env var).
	aiProvider := ai.New(ai.Config{
		BaseURL: cfg.AIBaseURL,
		APIKey:  cfg.AIAPIKey,
		Model:   cfg.AIModel,
	})
	if aiProvider.Enabled() {
		slog.Info("AI enabled", "base_url", cfg.AIBaseURL, "model", aiProvider.Model())
	}

	// pipelineCompleteFn is set after the HTTP handler is constructed below;
	// the engine fires this closure when each pipeline reaches a terminal
	// status so the HTTP layer's auto-merge scanner can run.
	var pipelineCompleteFn func(ctx context.Context, pipelineID int64, status string)

	ciEngine := ci.New(ci.Deps{
		Store:                 st,
		Git:                   gitSvc,
		WorkDir:               cfg.CIWorkDir(),
		ArtifactDir:           cfg.ArtifactsDir(),
		Workers:               cfg.CIWorkers,
		UseDocker:             cfg.CIDocker,
		RequireExternalRunner: cfg.CIRequireExternalRunner,
		ProtectSecrets:        cfg.CIProtectSecrets,
		APIBaseURL:            internalURL,
		SecretKey:             secretKey,
		OnJobFailure:          makeJobFailureHook(st, aiProvider),
		OnPipelineComplete: func(ctx context.Context, pipelineID int64, status string) {
			if pipelineCompleteFn != nil {
				pipelineCompleteFn(ctx, pipelineID, status)
			}
		},
	})
	ciEngine.Start()
	ciEngine.StartScheduler(ctx)
	defer ciEngine.Stop()
	leaseCtx, stopLeaseReaper := context.WithCancel(ctx)
	defer stopLeaseReaper()
	go reapRunnerLeases(leaseCtx, st)

	mailer := email.New(email.Config{
		Host: cfg.SMTPHost, Port: cfg.SMTPPort,
		Username: cfg.SMTPUsername, Password: cfg.SMTPPassword,
		From: cfg.SMTPFrom, UseTLS: cfg.SMTPUseTLS,
	})
	if mailer.Enabled() {
		slog.Info("SMTP enabled", "host", cfg.SMTPHost, "from", cfg.SMTPFrom)
	}
	// notifier uses PublicURL when set so emailed links are user-clickable;
	// falls back to the internal bind URL only when no public URL is configured.
	notifySite := internalURL
	if cfg.PublicURL != "" {
		notifySite = cfg.PublicURL
	}
	notifier := notify.New(st, mailer, notifySite)

	// Round 23: package registry blob store (under <data-dir>/registry).
	regBS, err := registry.New(cfg.DataDir, st)
	if err != nil {
		return fmt.Errorf("registry init: %w", err)
	}

	var auditEmitter *auditsink.Emitter
	rustAuditDelivery, err := st.AuditDeliveryUsesRust(ctx)
	if err != nil {
		return fmt.Errorf("read audit delivery engine: %w", err)
	}
	if !rustAuditDelivery {
		auditEmitter = auditsink.New(st)
		auditEmitter.Start(ctx)
		defer auditEmitter.Stop()
	}

	// Round 24: storage durability worker (scrub, orphan GC, log/artifact
	// retention, trash purge, repo size refresh, backup mirroring, post-push fsck).
	storageWorker := storage.New(storage.Config{
		LogRetainDays:      cfg.LogRetainDays,
		ArtifactRetainDays: cfg.ArtifactRetainDays,
		CacheRetainDays:    cfg.CacheRetainDays,
		ArtifactsDir:       cfg.ArtifactsDir(),
		DataDir:            cfg.DataDir,
		ReleaseAssetsDir:   cfg.ReleaseAssetsDir(),
		ObjectStorage:      objects,
		TrashRetainDays:    cfg.TrashRetainDays,
		BackupTargets:      cfg.BackupTargets,
	}, st, regBS, gitSvc, cfg.ReposDir(), cfg.BackupsDir())
	storageWorker.Start(ctx)
	defer storageWorker.Stop()

	httpHandler := httpsrv.NewHandler(httpsrv.Deps{
		Store:                    st,
		Auth:                     authSvc,
		ReposDir:                 cfg.ReposDir(),
		Events:                   emitter,
		CI:                       ciEngine,
		DependencyRescan:         dependencyRescanner,
		DependencyRescanInterval: cfg.OSVRescanInterval,
		ArgoCD:                   argoCD,
		InternalToken:            internalToken,
		InternalURL:              internalURL,
		PushJournal:              pushJournal,
		ArtifactsDir:             cfg.ArtifactsDir(),
		ObjectStorage:            objects,
		AssetsDir:                cfg.ReleaseAssetsDir(),
		AI:                       aiProvider,
		SecretKey:                secretKey,
		PushMirrorPolicy:         mirrorPolicy,
		RateLimitRPS:             cfg.RateLimitRPS,
		RateLimitBurst:           cfg.RateLimitBurst,
		TrustedProxyCIDRs:        cfg.TrustedProxyCIDRs,
		Notify:                   notifier,
		DataDir:                  cfg.DataDir,
		DBPath:                   cfg.DBPath(),
		BackupsDir:               cfg.BackupsDir(),
		HTTPAddr:                 cfg.HTTPAddr,
		SSHAddr:                  cfg.SSHAddr,
		HostKeyPath:              cfg.HostKeyPath(),
		LogBuffer:                logBuf,
		OIDC:                     oidcReg,
		SAML:                     samlReg,
		EnvOIDCNames:             cfg.OIDCProviders,
		EnvSAMLNames:             cfg.SAMLProviders,
		PublicURL:                cfg.PublicURL,
		SSHPublicHost:            cfg.SSHPublicHost,
		Registry:                 regBS,
		Storage:                  storageWorker,
		TrashRetainDays:          cfg.TrashRetainDays,
		AuditSink:                auditEmitter,
		BackupPassphrase:         cfg.BackupPassphrase,
		BackupScheduleHours:      cfg.BackupScheduleHours,
		CreateBackup:             snapshot.Create,
	})

	// Late-bind the engine's pipeline-complete hook now that httpHandler
	// exists. The closure captures *httpHandler so subsequent pipeline
	// terminations trigger the auto-merge scanner.
	pipelineCompleteFn = httpHandler.OnPipelineComplete

	// Start the periodic threshold-alerts evaluator. Canceled when ctx ends.
	httpHandler.StartAlerts(ctx)
	stopMergeQueue := httpHandler.StartMergeQueue(ctx)
	defer stopMergeQueue()
	stopSecretHistory := httpHandler.StartSecretHistory(ctx)
	defer stopSecretHistory()
	stopDependencyRescan := httpHandler.StartDependencyRescan(ctx)
	defer stopDependencyRescan()
	stopPushMirrors := httpHandler.PushMirrors.Start(ctx)
	defer stopPushMirrors()
	// Production-grade timeouts. WriteTimeout is generous because git push/clone
	// over smart-HTTP and CI log streams can take a while; if you proxy this with
	// nginx/caddy, that's the place to enforce stricter request-level timeouts.
	httpServer := &http.Server{
		Addr:              cfg.HTTPAddr,
		Handler:           httpHandler,
		ReadHeaderTimeout: 10 * time.Second,
		ReadTimeout:       60 * time.Second,
		WriteTimeout:      0, // disabled because of streaming endpoints (logs/SSE/git)
		IdleTimeout:       120 * time.Second,
		MaxHeaderBytes:    1 << 20, // 1 MiB
	}

	journalCtx, stopJournal := context.WithCancel(ctx)
	journalStopped := make(chan struct{})
	go func() {
		defer close(journalStopped)
		pushJournal.Run(journalCtx, httpHandler.DispatchReceivedPush, func(ctx context.Context, id int64) (string, error) {
			repo, err := st.GetRepoByID(ctx, id)
			if errors.Is(err, store.ErrNotFound) {
				return "", nil
			}
			if err != nil {
				return "", err
			}
			return gitSvc.Path(repo.OwnerUsername, repo.Name), nil
		})
	}()
	defer func() {
		stopJournal()
		<-journalStopped
	}()

	sshServer, err := ssh.New(ssh.Deps{
		Addr:          cfg.SSHAddr,
		HostKey:       cfg.HostKeyPath(),
		Store:         st,
		Auth:          authSvc,
		ReposDir:      cfg.ReposDir(),
		PushJournal:   pushJournal,
		InternalURL:   internalURL,
		InternalToken: internalToken,
	})
	if err != nil {
		return fmt.Errorf("ssh setup: %w", err)
	}
	bkSched := backup.NewScheduler(snapshot, cfg.BackupScheduleHours, cfg.BackupRetainCount)
	bkSched.Start(ctx)
	defer bkSched.Stop()

	errCh := make(chan error, 2)
	go func() {
		slog.Info("HTTP listening", "addr", cfg.HTTPAddr)
		if err := httpServer.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
			errCh <- fmt.Errorf("http: %w", err)
		}
	}()
	go func() {
		slog.Info("SSH listening", "addr", cfg.SSHAddr)
		if err := sshServer.ListenAndServe(); err != nil {
			errCh <- fmt.Errorf("ssh: %w", err)
		}
	}()

	select {
	case <-ctx.Done():
		slog.Info("shutdown requested")
	case err := <-errCh:
		slog.Error("server error", "err", err)
	}

	shutdownCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	_ = httpServer.Shutdown(shutdownCtx)
	_ = sshServer.Close()
	slog.Info("shutdown complete")
	return nil
}

func objectStorageConfig(cfg *config.Config) objectstore.S3Config {
	return objectstore.S3Config{Bucket: cfg.S3Bucket, Prefix: cfg.S3Prefix, Endpoint: cfg.S3Endpoint}
}

func reapRunnerLeases(ctx context.Context, st *store.Store) {
	ticker := time.NewTicker(15 * time.Second)
	defer ticker.Stop()
	for ctx.Err() == nil {
		reapCtx, cancel := context.WithTimeout(ctx, 10*time.Second)
		if err := st.ExpireRunnerLeases(reapCtx, time.Now()); err != nil && ctx.Err() == nil {
			slog.Warn("could not expire runner leases", "error", err)
		}
		cancel()
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
		}
	}
}

// refreshAllHooks updates the hooks in existing bare repositories.
func refreshAllHooks(ctx context.Context, st *store.Store, git *gitsvc.Service) error {
	repos, err := st.ListAccessibleRepos(ctx, 0, true)
	if err != nil {
		return err
	}
	var refreshErrors []error
	for _, repo := range repos {
		path := git.Path(repo.OwnerUsername, repo.Name)
		if _, err := os.Stat(path); err != nil {
			if !errors.Is(err, os.ErrNotExist) {
				refreshErrors = append(refreshErrors, err)
			}
			continue
		}
		if err := git.WriteReceiveHooks(path); err != nil {
			refreshErrors = append(refreshErrors, fmt.Errorf("repository %d: %w", repo.ID, err))
		}
	}
	return errors.Join(refreshErrors...)
}

// internalURLFromAddr converts a listen addr like ":8080" or "127.0.0.1:8080"
// into a URL the local hook script can call. Always uses 127.0.0.1 to avoid
// resolving the bind address.
func internalURLFromAddr(addr string) string {
	host := "127.0.0.1"
	port := "8080"
	if i := strings.LastIndex(addr, ":"); i >= 0 {
		port = addr[i+1:]
	}
	return fmt.Sprintf("http://%s:%s", host, port)
}
