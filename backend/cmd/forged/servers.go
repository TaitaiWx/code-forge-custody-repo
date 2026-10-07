package main

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/ai"
	"github.com/fengwenxuan/forged/internal/auditsink"
	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/backup"
	"github.com/fengwenxuan/forged/internal/ci"
	"github.com/fengwenxuan/forged/internal/config"
	"github.com/fengwenxuan/forged/internal/email"
	"github.com/fengwenxuan/forged/internal/events"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	httpsrv "github.com/fengwenxuan/forged/internal/http"
	"github.com/fengwenxuan/forged/internal/ldap"
	"github.com/fengwenxuan/forged/internal/notify"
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
		})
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

	// Internal token used between forged and its own git pre-receive hooks.
	internalToken, err := cfg.LoadOrCreateInternalToken()
	if err != nil {
		return fmt.Errorf("internal token: %w", err)
	}
	internalURL := internalURLFromAddr(cfg.HTTPAddr)

	// Refresh pre-receive hooks on every existing repo so policy changes apply.
	if err := refreshAllHooks(ctx, st, gitSvc, cfg.ReposDir()); err != nil {
		slog.Warn("hook refresh", "err", err)
	}

	secretKey := store.DeriveSecretKey(internalToken)

	bkSched := backup.NewScheduler(cfg.DataDir, cfg.BackupsDir(), cfg.BackupScheduleHours, cfg.BackupRetainCount)
	if cfg.BackupPassphrase != "" {
		bkSched.SetPassphrase(cfg.BackupPassphrase)
		slog.Info("backup encryption enabled (AES-GCM via Argon2id)")
	}
	bkSched.Start(ctx)
	defer bkSched.Stop()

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
		Store:        st,
		Git:          gitSvc,
		WorkDir:      cfg.CIWorkDir(),
		ArtifactDir:  cfg.ArtifactsDir(),
		Workers:      cfg.CIWorkers,
		UseDocker:    cfg.CIDocker,
		APIBaseURL:   internalURL,
		SecretKey:    secretKey,
		OnJobFailure: makeJobFailureHook(st, aiProvider),
		OnPipelineComplete: func(ctx context.Context, pipelineID int64, status string) {
			if pipelineCompleteFn != nil {
				pipelineCompleteFn(ctx, pipelineID, status)
			}
		},
	})
	ciEngine.Start()
	ciEngine.StartScheduler(ctx)
	defer ciEngine.Stop()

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

	// Round 25: audit sink emitter — fans events to file/syslog/webhook.
	auditEmitter := auditsink.New(st)
	auditEmitter.Start(ctx)
	defer auditEmitter.Stop()

	// Round 24: storage durability worker (scrub, orphan GC, log/artifact
	// retention, trash purge, repo size refresh, backup mirroring, post-push fsck).
	storageWorker := storage.New(storage.Config{
		LogRetainDays:      cfg.LogRetainDays,
		ArtifactRetainDays: cfg.ArtifactRetainDays,
		TrashRetainDays:    cfg.TrashRetainDays,
		BackupTargets:      cfg.BackupTargets,
	}, st, regBS, gitSvc, cfg.ReposDir(), cfg.BackupsDir())
	storageWorker.Start(ctx)
	defer storageWorker.Stop()

	httpHandler := httpsrv.NewHandler(httpsrv.Deps{
		Store:            st,
		Auth:             authSvc,
		ReposDir:         cfg.ReposDir(),
		Events:           emitter,
		CI:               ciEngine,
		InternalToken:    internalToken,
		InternalURL:      internalURL,
		ArtifactsDir:     cfg.ArtifactsDir(),
		AssetsDir:        cfg.ReleaseAssetsDir(),
		AI:               aiProvider,
		SecretKey:        secretKey,
		RateLimitRPS:     cfg.RateLimitRPS,
		RateLimitBurst:   cfg.RateLimitBurst,
		Notify:           notifier,
		DataDir:          cfg.DataDir,
		DBPath:           cfg.DBPath(),
		BackupsDir:       cfg.BackupsDir(),
		HTTPAddr:         cfg.HTTPAddr,
		SSHAddr:          cfg.SSHAddr,
		HostKeyPath:      cfg.HostKeyPath(),
		LogBuffer:        logBuf,
		OIDC:             oidcReg,
		SAML:             samlReg,
		EnvOIDCNames:     cfg.OIDCProviders,
		EnvSAMLNames:     cfg.SAMLProviders,
		PublicURL:        cfg.PublicURL,
		SSHPublicHost:    cfg.SSHPublicHost,
		Registry:         regBS,
		Storage:          storageWorker,
		TrashRetainDays:  cfg.TrashRetainDays,
		AuditSink:        auditEmitter,
		BackupPassphrase: cfg.BackupPassphrase,
	})

	// Late-bind the engine's pipeline-complete hook now that httpHandler
	// exists. The closure captures *httpHandler so subsequent pipeline
	// terminations trigger the auto-merge scanner.
	pipelineCompleteFn = httpHandler.OnPipelineComplete

	// One-time backfill of the entity (users + repos) FTS5 index — cheap.
	if err := st.ReindexAllEntities(ctx); err != nil {
		slog.Warn("entity reindex", "err", err)
	}
	// Boot DB-stored SSO providers (alongside env-defined ones). Failures on
	// individual providers are logged inside; a typo'd issuer can't crash boot.
	httpHandler.LoadDBSSOProviders()
	// Start the periodic threshold-alerts evaluator. Canceled when ctx ends.
	httpHandler.StartAlerts(ctx)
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

	// SSH push hook (runs after git-receive-pack succeeds via system git).
	pushHook := func(repo *store.Repo, before, after map[string]string, pusherUsername string) {
		actorID := int64(0)
		if pusherUsername != "" {
			if u, err := st.GetUserByUsername(context.Background(), pusherUsername); err == nil {
				actorID = u.ID
			}
		}
		for ref, newSHA := range after {
			oldSHA := before[ref]
			if oldSHA == newSHA {
				continue
			}
			payload := map[string]any{
				"ref": ref, "old_sha": oldSHA, "new_sha": newSHA, "pusher": pusherUsername,
				"repo": map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
			}
			emitter.Emit(context.Background(), repo.ID, "push", payload)
			st.RecordActivity(context.Background(), repo.ID, actorID, "push", payload)
			if len(newSHA) == 40 && newSHA != "0000000000000000000000000000000000000000" {
				if pid, err := ciEngine.TriggerPush(context.Background(), repo, ref, newSHA); err == nil && pid > 0 {
					slog.Info("ci: pipeline queued (ssh)", "repo", repo.OwnerUsername+"/"+repo.Name, "ref", ref, "pipeline", pid)
				} else if err != nil {
					slog.Warn("ci: trigger failed (ssh)", "err", err)
				}
			}
			branch := strings.TrimPrefix(ref, "refs/heads/")
			if branch == repo.DefaultBranch {
				go reindex(st, gitSvc, repo, branch, newSHA)
				// Round 23: refresh license + contributors after each push to default branch.
				go httpHandler.RefreshAfterPush(repo.ID)
			}
			// Round 24: queue post-push git-fsck.
			if newSHA != "0000000000000000000000000000000000000000" && storageWorker != nil {
				storageWorker.QueueFsck(repo.ID)
			}
		}
	}

	sshServer, err := ssh.New(ssh.Deps{
		Addr:          cfg.SSHAddr,
		HostKey:       cfg.HostKeyPath(),
		Store:         st,
		Auth:          authSvc,
		ReposDir:      cfg.ReposDir(),
		OnPush:        pushHook,
		InternalURL:   internalURL,
		InternalToken: internalToken,
	})
	if err != nil {
		return fmt.Errorf("ssh setup: %w", err)
	}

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

// refreshAllHooks walks <reposDir>/<owner>/<name>.git directories and refreshes
// the pre-receive hook so that all repos use the latest hook script.
func refreshAllHooks(ctx context.Context, st *store.Store, git *gitsvc.Service, reposDir string) error {
	users, err := st.ListUsers(ctx)
	if err != nil {
		return err
	}
	for _, u := range users {
		repos, err := st.ListReposByOwner(ctx, u.ID)
		if err != nil {
			continue
		}
		for _, r := range repos {
			path := filepath.Join(reposDir, u.Username, r.Name+".git")
			if _, err := os.Stat(path); err == nil {
				_ = git.WritePreReceiveHook(path)
			}
		}
	}
	return nil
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

func reindex(st *store.Store, git *gitsvc.Service, repo *store.Repo, branch, sha string) {
	ctx := context.Background()
	if err := st.PurgeIndex(ctx, repo.ID, branch); err != nil {
		slog.Warn("search: purge", "err", err)
		return
	}
	files, err := git.CollectIndexable(repo.OwnerUsername, repo.Name, sha)
	if err != nil {
		slog.Warn("search: collect", "err", err)
		return
	}
	for _, f := range files {
		_ = st.IndexFile(ctx, repo.ID, branch, f.Path, f.Content)
	}
	slog.Info("search: indexed (ssh)", "repo", repo.OwnerUsername+"/"+repo.Name, "files", len(files))
}
