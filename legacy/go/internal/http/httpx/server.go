// Package httpx holds the pieces every HTTP domain package shares: the
// dependency bundle (Server), JSON/error response helpers, auth-context
// helpers, repo/PR/issue loading with permission checks, audit logging,
// public-URL resolution, the post-push hook, and the DTOs that more than one
// domain renders.
//
// Domain packages (repo, pull, issue, pipeline, ...) embed *Server in their
// own Handler type, so handler code reads h.Store / h.LoadRepo(...) exactly
// as it did when everything lived in one package.
package httpx

import (
	"context"
	"time"

	"github.com/fengwenxuan/forged/internal/ai"
	"github.com/fengwenxuan/forged/internal/argocd"
	"github.com/fengwenxuan/forged/internal/auditsink"
	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/ci"
	"github.com/fengwenxuan/forged/internal/depreport"
	"github.com/fengwenxuan/forged/internal/events"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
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
)

// Server is the dependency bundle shared by every domain handler. It is
// built once by the root http package (NewHandler) and is read-only after
// construction; optional dependencies are nil when disabled.
type Server struct {
	Store                    *store.Store
	Auth                     *auth.Service
	Git                      *gitsvc.Service
	Events                   events.Sink
	CI                       *ci.Engine
	DependencyRescan         *depreport.OSVClient
	DependencyRescanInterval time.Duration
	ArgoCD                   *argocd.Provider
	AI                       *ai.Provider
	MCP                      *mcp.Server
	Notify                   *notify.Service
	SecretKey                []byte
	InternalToken            string
	InternalURL              string
	PushJournal              *gitsvc.PushJournal
	PushMirrors              *mirror.Service
	Passkeys                 *passkey.Service
	ArtifactsDir             string
	AssetsDir                string
	ObjectStorage            objectstore.Store

	// Round 9 — system console
	DataDir       string
	DBPath        string
	BackupsDir    string
	HTTPAddr      string
	SSHAddr       string
	HostKeyPath   string
	LogBuf        *sysinfo.LogBuffer
	RepoSizeCache *sysinfo.RepoSizeCache
	OIDC          *oidc.Registry
	SAML          *samlauth.Registry
	EnvOIDCNames  map[string]bool
	EnvSAMLNames  map[string]bool
	ssoCache      ssoProviderCache
	PublicBase    string // FORGED_PUBLIC_URL, normalized (no trailing slash)
	SSHPublicHost string // FORGED_SSH_PUBLIC_HOST or auto-derived
	Registry      *registry.BlobStore
	Storage       *storage.Worker
	TrashRetain   int
	AuditSink     *auditsink.Emitter
	BackupPass    string
	CreateBackup  func(context.Context) (string, error)

	// Effective per-IP rate limit (defaults applied); enforced by the root
	// middleware and surfaced read-only in the admin system config.
	RateLimitRPS   float64
	RateLimitBurst float64
}

func (s *Server) DependencyRescanSource() string {
	if s.DependencyRescan == nil {
		return ""
	}
	return s.DependencyRescan.Source()
}

const CSRFCookieName = "forged_csrf"
