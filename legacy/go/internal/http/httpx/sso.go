package httpx

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"sort"
	"sync"
	"time"

	"golang.org/x/sync/singleflight"

	"github.com/fengwenxuan/forged/internal/oidc"
	"github.com/fengwenxuan/forged/internal/samlauth"
	"github.com/fengwenxuan/forged/internal/store"
)

var ErrSSODisabled = errors.New("SSO provider type is disabled")

type SSOProvider struct {
	OIDC    *oidc.Provider
	SAML    *samlauth.Provider
	Version *store.SSOProviderVersion // nil for an environment-defined provider
}

type ssoProviderCache struct {
	providers sync.Map // kind and name → *SSOProvider
	load      singleflight.Group
}

func (h *Server) SSOEnabled(kind string) bool {
	return (kind == "oidc" && h.OIDC != nil) || (kind == "saml" && h.SAML != nil)
}

func (h *Server) staticSSOProvider(kind, name string) *SSOProvider {
	switch kind {
	case "oidc":
		if h.OIDC != nil {
			if p, ok := h.OIDC.Get(name); ok {
				return &SSOProvider{OIDC: p}
			}
		}
	case "saml":
		if h.SAML != nil {
			if p, ok := h.SAML.Get(name); ok {
				return &SSOProvider{SAML: p}
			}
		}
	}
	return nil
}

func (h *Server) SSOPinned(kind, name string) bool {
	return (kind == "oidc" && h.EnvOIDCNames[name]) || (kind == "saml" && h.EnvSAMLNames[name]) || h.staticSSOProvider(kind, name) != nil
}

// ResolveSSO checks the authoritative configuration before using a cached
// provider. No TTL can extend a deleted or superseded provider's lifetime.
func (h *Server) ResolveSSO(ctx context.Context, kind, name string) (*SSOProvider, error) {
	if !h.SSOEnabled(kind) {
		return nil, ErrSSODisabled
	}
	if p := h.staticSSOProvider(kind, name); p != nil {
		return p, nil
	}
	if h.SSOPinned(kind, name) {
		return nil, store.ErrNotFound
	}
	cacheKey := kind + "/" + name
	version, err := h.Store.GetSSOProviderVersion(ctx, kind, name)
	if err != nil {
		if errors.Is(err, store.ErrNotFound) {
			h.ssoCache.providers.Delete(cacheKey)
		}
		return nil, err
	}
	if cached, ok := h.ssoCache.providers.Load(cacheKey); ok {
		p := cached.(*SSOProvider)
		if *p.Version == version {
			return p, nil
		}
	}
	flightKey := fmt.Sprintf("%d/%s/%s", version.ID, version.Revision, version.UpdatedAt)
	loaded := h.ssoCache.load.DoChan(flightKey, func() (any, error) {
		loadCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 15*time.Second)
		defer cancel()
		config, err := h.Store.GetSSOProviderAtVersion(loadCtx, version, h.SecretKey)
		if err != nil {
			return nil, err
		}
		p, err := h.BuildSSOProvider(loadCtx, *config)
		if err != nil {
			return nil, err
		}
		if err := h.Store.CheckSSOProviderVersion(loadCtx, version); err != nil {
			return nil, err
		}
		p.Version = &version
		h.ssoCache.providers.Store(cacheKey, p)
		return p, nil
	})
	select {
	case <-ctx.Done():
		return nil, ctx.Err()
	case result := <-loaded:
		if result.Err != nil {
			return nil, result.Err
		}
		return result.Val.(*SSOProvider), nil
	}
}

// BuildSSOProvider validates the configuration without changing live state.
func (h *Server) BuildSSOProvider(ctx context.Context, p store.SSOProvider) (*SSOProvider, error) {
	if !h.SSOEnabled(p.Kind) {
		return nil, ErrSSODisabled
	}
	if p.Kind == "oidc" {
		issuer, _ := p.Config["issuer"].(string)
		clientID, _ := p.Config["client_id"].(string)
		clientSecret, _ := p.Config["client_secret"].(string)
		if issuer == "" || clientID == "" {
			return nil, errors.New("oidc config requires `issuer` and `client_id`")
		}
		var scopes []string
		if values, ok := p.Config["scopes"].([]any); ok {
			for _, value := range values {
				if scope, ok := value.(string); ok {
					scopes = append(scopes, scope)
				}
			}
		}
		provider, err := oidc.NewWithContext(ctx, oidc.ProviderConfig{
			Name: p.Name, DisplayName: p.DisplayName, Issuer: issuer,
			ClientID: clientID, ClientSecret: clientSecret, Scopes: scopes,
		})
		if err != nil {
			return nil, fmt.Errorf("oidc validate: %w", err)
		}
		return &SSOProvider{OIDC: provider}, nil
	}
	entityID, _ := p.Config["entity_id"].(string)
	idpURL, _ := p.Config["idp_metadata_url"].(string)
	idpXML, _ := p.Config["idp_metadata_xml"].(string)
	spCert, _ := p.Config["sp_cert_pem"].(string)
	spKey, _ := p.Config["sp_key_pem"].(string)
	publicURL, _ := p.Config["public_url"].(string)
	if publicURL == "" {
		publicURL = h.PublicBase
	}
	if idpURL == "" && idpXML == "" {
		return nil, errors.New("saml config requires `idp_metadata_url` or `idp_metadata_xml`")
	}
	if spCert == "" || spKey == "" {
		return nil, errors.New("saml config requires `sp_cert_pem` and `sp_key_pem` (generate with `forged saml-keygen`)")
	}
	provider, err := samlauth.NewWithContext(ctx, samlauth.ProviderConfig{
		Name: p.Name, DisplayName: p.DisplayName, EntityID: entityID,
		IdPMetadataURL: idpURL, IdPMetadataXML: idpXML, SPCertPEM: spCert, SPKeyPEM: spKey, PublicURL: publicURL,
	}, h.Store)
	if err != nil {
		return nil, fmt.Errorf("saml validate: %w", err)
	}
	return &SSOProvider{SAML: provider}, nil
}

type SSODisplay struct {
	Name        string `json:"name"`
	DisplayName string `json:"display_name"`
}

type SSOSummary struct {
	SSODisplay
	Kind   string `json:"kind"`
	Source string `json:"source"`
}

func (h *Server) SSOProviderList(ctx context.Context, kind string) ([]SSOSummary, error) {
	out := []SSOSummary{}
	if h.OIDC != nil && (kind == "" || kind == "oidc") {
		for _, info := range h.OIDC.List() {
			out = append(out, SSOSummary{SSODisplay{info.Name, info.DisplayName}, "oidc", "env"})
		}
	}
	if h.SAML != nil && (kind == "" || kind == "saml") {
		for _, info := range h.SAML.List() {
			out = append(out, SSOSummary{SSODisplay{info.Name, info.DisplayName}, "saml", "env"})
		}
	}
	if (kind != "" && !h.SSOEnabled(kind)) || (h.OIDC == nil && h.SAML == nil) {
		return out, nil
	}
	providers, err := h.Store.ListSSOProviderInfo(ctx, kind)
	if err != nil {
		return nil, err
	}
	for _, p := range providers {
		if h.SSOEnabled(p.Kind) && !h.SSOPinned(p.Kind, p.Name) {
			if p.Kind == "oidc" && p.DisplayName == "" {
				p.DisplayName = p.Name
			}
			out = append(out, SSOSummary{SSODisplay{p.Name, p.DisplayName}, p.Kind, "db"})
		}
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].Kind != out[j].Kind {
			return out[i].Kind < out[j].Kind
		}
		return out[i].Name < out[j].Name
	})
	return out, nil
}

func (h *Server) WritePublicSSOProviders(w http.ResponseWriter, r *http.Request, kind string) {
	w.Header().Set("Cache-Control", "no-store")
	providers, err := h.SSOProviderList(r.Context(), kind)
	if err != nil {
		WriteSSOError(w, err)
		return
	}
	display := make([]SSODisplay, 0, len(providers))
	for _, p := range providers {
		display = append(display, p.SSODisplay)
	}
	WriteJSON(w, http.StatusOK, display)
}

func WriteSSOError(w http.ResponseWriter, err error) {
	switch {
	case errors.Is(err, store.ErrNotFound):
		WriteError(w, http.StatusNotFound, "unknown provider")
	case errors.Is(err, store.ErrSSOProviderChanged):
		WriteError(w, http.StatusConflict, "SSO provider changed, start login again")
	case errors.Is(err, ErrSSODisabled):
		WriteError(w, http.StatusServiceUnavailable, "SSO provider type is disabled")
	default:
		slog.Warn("resolve SSO provider", "err", err)
		WriteError(w, http.StatusServiceUnavailable, "SSO configuration unavailable")
	}
}
