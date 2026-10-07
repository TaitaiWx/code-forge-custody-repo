package http

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/oidc"
	"github.com/fengwenxuan/forged/internal/samlauth"
	"github.com/fengwenxuan/forged/internal/store"
)

// =============================================================================
// SSO admin endpoints — manage SAML/OIDC providers WITHOUT a server restart.
//
//   GET    /api/admin/sso/providers              — list (env + DB providers)
//   POST   /api/admin/sso/providers              — create/upsert a provider
//   DELETE /api/admin/sso/providers/{kind}/{name} — remove (DB-only; env-defined ones return 409)
//
// Persisted provider configs are stored in the `sso_providers` table; AES-GCM
// encrypted when FORGED_SECRET_KEY is set, plain JSON otherwise. On every
// CRUD, the in-memory registry (samlauth.Registry / oidc.Registry) is rebuilt
// for that provider so changes take effect immediately.
//
// Env-var providers (FORGED_OIDC_PROVIDERS / FORGED_SAML_PROVIDERS) still load
// at boot and shadow same-named DB providers — admins can pin a provider as
// non-deletable by configuring it in env.
// =============================================================================

type ssoProviderDTO struct {
	Kind        string         `json:"kind"`
	Name        string         `json:"name"`
	DisplayName string         `json:"display_name"`
	Source      string         `json:"source"` // "db" | "env"
	Config      map[string]any `json:"config,omitempty"`
}

func (h *Handler) handleListSSOProviders(w http.ResponseWriter, r *http.Request) {
	out := []ssoProviderDTO{}
	envOIDC, envSAML := h.envProviderNames()
	if h.oidc != nil {
		for _, info := range h.oidc.List() {
			src := "env"
			if !envOIDC[info.Name] {
				src = "db"
			}
			out = append(out, ssoProviderDTO{Kind: "oidc", Name: info.Name, DisplayName: info.DisplayName, Source: src})
		}
	}
	if h.saml != nil {
		for _, info := range h.saml.List() {
			src := "env"
			if !envSAML[info.Name] {
				src = "db"
			}
			out = append(out, ssoProviderDTO{Kind: "saml", Name: info.Name, DisplayName: info.DisplayName, Source: src})
		}
	}
	writeJSON(w, http.StatusOK, out)
}

type createSSOProviderReq struct {
	Kind        string         `json:"kind"`
	Name        string         `json:"name"`
	DisplayName string         `json:"display_name"`
	Config      map[string]any `json:"config"`
}

func (h *Handler) handleCreateSSOProvider(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil || !u.IsAdmin {
		writeError(w, http.StatusForbidden, "admin only")
		return
	}
	var req createSSOProviderReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	req.Kind = strings.ToLower(strings.TrimSpace(req.Kind))
	req.Name = strings.TrimSpace(req.Name)
	if req.Kind != "oidc" && req.Kind != "saml" {
		writeError(w, http.StatusBadRequest, "kind must be 'oidc' or 'saml'")
		return
	}
	if !validProviderName(req.Name) {
		writeError(w, http.StatusBadRequest, "name must match [a-z0-9_-]+ (1-32 chars)")
		return
	}
	envOIDC, envSAML := h.envProviderNames()
	if (req.Kind == "oidc" && envOIDC[req.Name]) || (req.Kind == "saml" && envSAML[req.Name]) {
		writeError(w, http.StatusConflict, "name reserved by env config (FORGED_"+strings.ToUpper(req.Kind)+"_PROVIDERS); pick a different name or remove the env var")
		return
	}

	// Validate the config can build a working provider BEFORE persisting —
	// so a typo'd issuer URL fails loudly here, not silently on next login.
	if err := h.validateAndApplySSO(req.Kind, req.Name, req.DisplayName, req.Config); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}

	id, err := h.store.CreateSSOProvider(r.Context(), store.SSOProvider{
		Kind:        req.Kind,
		Name:        req.Name,
		DisplayName: req.DisplayName,
		Config:      req.Config,
	}, h.secretKey)
	if err != nil {
		// Roll back the in-memory registration if DB insert fails.
		h.removeFromRegistry(req.Kind, req.Name)
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.audit(r, "sso.provider.upsert", "system", 0, req.Kind+":"+req.Name, map[string]any{"id": id})
	writeJSON(w, http.StatusCreated, map[string]any{"id": id, "kind": req.Kind, "name": req.Name})
}

func (h *Handler) handleDeleteSSOProvider(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil || !u.IsAdmin {
		writeError(w, http.StatusForbidden, "admin only")
		return
	}
	kind := strings.ToLower(chi.URLParam(r, "kind"))
	name := chi.URLParam(r, "name")
	if kind != "oidc" && kind != "saml" {
		writeError(w, http.StatusBadRequest, "kind must be 'oidc' or 'saml'")
		return
	}
	envOIDC, envSAML := h.envProviderNames()
	if (kind == "oidc" && envOIDC[name]) || (kind == "saml" && envSAML[name]) {
		writeError(w, http.StatusConflict, "provider is defined by env config; remove FORGED_"+strings.ToUpper(kind)+"_PROVIDERS instead")
		return
	}
	if err := h.store.DeleteSSOProvider(r.Context(), kind, name); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			writeError(w, http.StatusNotFound, "not found")
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.removeFromRegistry(kind, name)
	h.audit(r, "sso.provider.delete", "system", 0, kind+":"+name, nil)
	w.WriteHeader(http.StatusNoContent)
}

// validateAndApplySSO constructs the provider object (which performs network
// validation against the IdP) and registers it. On failure it leaves the
// in-memory registry untouched.
func (h *Handler) validateAndApplySSO(kind, name, displayName string, cfg map[string]any) error {
	switch kind {
	case "oidc":
		if h.oidc == nil {
			return fmt.Errorf("oidc subsystem not initialized")
		}
		issuer, _ := cfg["issuer"].(string)
		clientID, _ := cfg["client_id"].(string)
		clientSecret, _ := cfg["client_secret"].(string)
		if issuer == "" || clientID == "" {
			return fmt.Errorf("oidc config requires `issuer` and `client_id`")
		}
		var scopes []string
		if v, ok := cfg["scopes"].([]any); ok {
			for _, s := range v {
				if str, ok := s.(string); ok {
					scopes = append(scopes, str)
				}
			}
		}
		p, err := oidc.New(oidc.ProviderConfig{
			Name:         name,
			DisplayName:  displayName,
			Issuer:       issuer,
			ClientID:     clientID,
			ClientSecret: clientSecret,
			Scopes:       scopes,
		})
		if err != nil {
			return fmt.Errorf("oidc validate: %w", err)
		}
		h.oidc.Register(p)
		return nil
	case "saml":
		if h.saml == nil {
			return fmt.Errorf("saml subsystem not initialized")
		}
		entityID, _ := cfg["entity_id"].(string)
		idpURL, _ := cfg["idp_metadata_url"].(string)
		idpXML, _ := cfg["idp_metadata_xml"].(string)
		spCert, _ := cfg["sp_cert_pem"].(string)
		spKey, _ := cfg["sp_key_pem"].(string)
		publicURL, _ := cfg["public_url"].(string)
		if publicURL == "" {
			publicURL = h.publicBase
		}
		if idpURL == "" && idpXML == "" {
			return fmt.Errorf("saml config requires `idp_metadata_url` or `idp_metadata_xml`")
		}
		if spCert == "" || spKey == "" {
			return fmt.Errorf("saml config requires `sp_cert_pem` and `sp_key_pem` (generate with `forged saml-keygen`)")
		}
		p, err := samlauth.New(samlauth.ProviderConfig{
			Name:           name,
			DisplayName:    displayName,
			EntityID:       entityID,
			IdPMetadataURL: idpURL,
			IdPMetadataXML: idpXML,
			SPCertPEM:      spCert,
			SPKeyPEM:       spKey,
			PublicURL:      publicURL,
		})
		if err != nil {
			return fmt.Errorf("saml validate: %w", err)
		}
		h.saml.Register(p)
		return nil
	}
	return fmt.Errorf("unknown kind: %s", kind)
}

func (h *Handler) removeFromRegistry(kind, name string) {
	switch kind {
	case "oidc":
		if h.oidc != nil {
			h.oidc.Remove(name)
		}
	case "saml":
		if h.saml != nil {
			h.saml.Remove(name)
		}
	}
}

// envProviderNames returns the (oidc, saml) sets of names defined via env config.
// Used to mark them non-deletable in the admin UI.
func (h *Handler) envProviderNames() (map[string]bool, map[string]bool) {
	if h.envOIDCNames == nil {
		h.envOIDCNames = map[string]bool{}
	}
	if h.envSAMLNames == nil {
		h.envSAMLNames = map[string]bool{}
	}
	return h.envOIDCNames, h.envSAMLNames
}

func stringsToSet(s []string) map[string]bool {
	out := map[string]bool{}
	for _, v := range s {
		out[v] = true
	}
	return out
}

// LoadDBSSOProviders is called at boot AFTER env-defined providers are
// registered. It loads any DB-stored providers and registers them too. Errors
// on individual providers are logged but don't fail boot — a single malformed
// provider shouldn't take down the server.
func (h *Handler) LoadDBSSOProviders() {
	if h.store == nil {
		return
	}
	ctx := context.Background()
	dbProvs, err := h.store.ListSSOProviders(ctx, "", h.secretKey)
	if err != nil {
		return
	}
	for _, p := range dbProvs {
		// Skip if env already claimed this name.
		if (p.Kind == "oidc" && h.envOIDCNames[p.Name]) || (p.Kind == "saml" && h.envSAMLNames[p.Name]) {
			continue
		}
		if err := h.validateAndApplySSO(p.Kind, p.Name, p.DisplayName, p.Config); err != nil {
			// Log but continue — a typo'd issuer shouldn't kill boot.
			slog.Warn("sso: skipped DB provider", "kind", p.Kind, "name", p.Name, "err", err)
		}
	}
}

func validProviderName(s string) bool {
	if s == "" || len(s) > 32 {
		return false
	}
	for _, c := range s {
		switch {
		case c >= 'a' && c <= 'z':
		case c >= '0' && c <= '9':
		case c == '-' || c == '_':
		default:
			return false
		}
	}
	return true
}
