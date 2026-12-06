package packages

import (
	"encoding/base64"
	"encoding/json"
	"net/http"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/registry"
	"github.com/fengwenxuan/forged/internal/store"
)

// =============================================================================
// Registry token management
// =============================================================================

type createRegistryTokenReq struct {
	Name  string `json:"name"`
	Scope string `json:"scope"`
}

func (h *Handler) ListRegistryTokens(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	toks, err := h.Store.ListRegistryTokens(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := []map[string]any{}
	for _, t := range toks {
		out = append(out, map[string]any{
			"id": t.ID, "name": t.Name, "scope": t.Scope,
			"created_at": t.CreatedAt, "last_used_at": t.LastUsedAt,
		})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) CreateRegistryToken(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	var req createRegistryTokenReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.Name == "" {
		req.Name = "default"
	}
	plain, tok, err := h.Store.CreateRegistryToken(r.Context(), u.ID, req.Name, req.Scope)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "registry_token.create", "user", u.ID, u.Username, map[string]any{"token_id": tok.ID, "name": tok.Name})
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{
		"id": tok.ID, "name": tok.Name, "scope": tok.Scope,
		"token": plain,
		"hint":  "Save this token now — it won't be shown again. Use as 'docker login -u <username> -p <token>' or 'npm config set //host/:_authToken=<token>'.",
	})
}

func (h *Handler) DeleteRegistryToken(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	idStr := chi.URLParam(r, "id")
	id, err := strconv.ParseInt(idStr, 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "bad id")
		return
	}
	if err := h.Store.DeleteRegistryToken(r.Context(), u.ID, id); err != nil {
		httpx.WriteError(w, http.StatusNotFound, err.Error())
		return
	}
	h.Audit(r, "registry_token.delete", "user", u.ID, u.Username, map[string]any{"token_id": id})
	w.WriteHeader(http.StatusNoContent)
}

// =============================================================================
// Auth helper for registry handlers — accepts Basic + Bearer + session cookie.
// =============================================================================

// registryAuth is the function passed to the registry handlers. It honors:
//   - Authorization: Basic <user:pass-or-token>  (docker login / maven / pypi)
//   - Authorization: Bearer <token>              (npm)
//   - Session cookie                              (web UI calls)
func (h *Handler) registryAuth(r *http.Request) (*store.User, bool) {
	// Session first (web UI).
	if u := auth.FromContext(r.Context()); u != nil {
		su, err := h.Store.GetUserByID(r.Context(), u.ID)
		if err == nil {
			return su, true
		}
	}
	authz := r.Header.Get("Authorization")
	if strings.HasPrefix(authz, "Basic ") {
		raw, err := base64.StdEncoding.DecodeString(strings.TrimPrefix(authz, "Basic "))
		if err != nil {
			return nil, false
		}
		parts := strings.SplitN(string(raw), ":", 2)
		if len(parts) != 2 {
			return nil, false
		}
		_, password := parts[0], parts[1]
		// Treat the password as a registry token first.
		if u, token, err := h.Store.FindUserByRegistryToken(r.Context(), password); err == nil {
			return userForRegistryScope(r, u, token.Scope)
		}
		// Fall back to plaintext password (interactive `docker login`).
		// We can't check it here without auth.Service injecting itself, but
		// the auth service is on h.auth.
		if h.Auth != nil {
			if sess, _, _, err := h.Auth.Login(r.Context(), parts[0], password, "", ""); err == nil {
				_ = sess
				if u, err := h.Store.GetUserByUsername(r.Context(), parts[0]); err == nil {
					return u, true
				}
			}
		}
		return nil, false
	}
	if strings.HasPrefix(authz, "Bearer ") {
		token := strings.TrimPrefix(authz, "Bearer ")
		if u, record, err := h.Store.FindUserByRegistryToken(r.Context(), token); err == nil {
			return userForRegistryScope(r, u, record.Scope)
		}
	}
	return nil, false
}

func userForRegistryScope(r *http.Request, user *store.User, scope string) (*store.User, bool) {
	read := (r.Method == http.MethodGet || r.Method == http.MethodHead) && !strings.Contains(r.URL.Path, "/blobs/uploads/")
	for _, permission := range strings.Split(scope, ",") {
		switch strings.TrimSpace(permission) {
		case "write:packages", "registry:write", "write":
			return user, true
		case "read:packages", "registry:read", "read":
			if read {
				return user, true
			}
		}
	}
	return nil, false
}

// =============================================================================
// User-facing package list (web UI)
// =============================================================================

func (h *Handler) ListPackages(w http.ResponseWriter, r *http.Request) {
	owner := chi.URLParam(r, "owner")
	if owner == "" {
		u := auth.FromContext(r.Context())
		if u == nil {
			httpx.WriteError(w, http.StatusBadRequest, "owner required")
			return
		}
		owner = u.Username
	}
	pkgs, err := h.Store.ListPackagesByOwner(r.Context(), owner)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := []map[string]any{}
	for _, p := range pkgs {
		// Skip private packages the viewer can't read.
		if p.Visibility == "private" {
			u := auth.FromContext(r.Context())
			if u == nil || !h.Store.CanReadPackage(r.Context(), p, u.ID, u.IsAdmin) {
				continue
			}
		}
		versions, _ := h.Store.ListPackageVersions(r.Context(), p.ID)
		out = append(out, map[string]any{
			"id": p.ID, "registry": p.Registry, "scope": p.Scope, "name": p.Name,
			"owner": p.OwnerLogin, "visibility": p.Visibility, "description": p.Description,
			"updated_at": p.UpdatedAt, "version_count": len(versions),
		})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) GetPackage(w http.ResponseWriter, r *http.Request) {
	owner := chi.URLParam(r, "owner")
	registryName := chi.URLParam(r, "registry")
	scope := r.URL.Query().Get("scope")
	name := chi.URLParam(r, "name")
	pkg, err := h.Store.GetPackage(r.Context(), owner, registryName, scope, name)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "not found")
		return
	}
	if pkg.Visibility == "private" {
		u := auth.FromContext(r.Context())
		if u == nil || !h.Store.CanReadPackage(r.Context(), pkg, u.ID, u.IsAdmin) {
			httpx.WriteError(w, http.StatusUnauthorized, "auth required")
			return
		}
	}
	versions, _ := h.Store.ListPackageVersions(r.Context(), pkg.ID)
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"package":  pkg,
		"versions": versions,
	})
}

// =============================================================================
// Wiring (called from server.go to mount registry routes)
// =============================================================================

func (h *Handler) WireRoutes(r chi.Router, bs *registry.BlobStore) {
	docker := registry.NewDockerHandler(bs, h.Store, h.registryAuth)
	npm := registry.NewNpmHandler(bs, h.Store, h.registryAuth)
	mvn := registry.NewMavenHandler(bs, h.Store, h.registryAuth)
	pypi := registry.NewPyPIHandler(bs, h.Store, h.registryAuth)
	// Docker uses the special /v2/* root that the docker CLI hard-codes.
	r.Handle("/v2", docker)
	r.Handle("/v2/*", docker)
	// Other registries live under /api/registry/*
	r.Handle("/api/registry/npm/*", http.HandlerFunc(npm.ServeHTTP))
	r.Handle("/api/registry/npm", http.HandlerFunc(npm.ServeHTTP))
	r.Handle("/api/registry/maven/*", http.HandlerFunc(mvn.ServeHTTP))
	r.Handle("/api/registry/pypi", http.HandlerFunc(pypi.ServeHTTP))
	r.Handle("/api/registry/pypi/*", http.HandlerFunc(pypi.ServeHTTP))
}
