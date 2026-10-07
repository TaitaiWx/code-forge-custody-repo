package http

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

type tokenDTO struct {
	ID         int64   `json:"id"`
	Name       string  `json:"name"`
	Scopes     string  `json:"scopes"`
	CreatedAt  string  `json:"created_at"`
	LastUsedAt *string `json:"last_used_at,omitempty"`
}

// createTokenReq accepts `scopes` as either a comma-string ("repo:read,repo:write")
// or an array (["repo:read","repo:write"]). The array form matches GitHub/GitLab
// conventions and is what most CI scripts produce.
type createTokenReq struct {
	Name   string          `json:"name"`
	Scopes json.RawMessage `json:"scopes"`
}

func (r createTokenReq) ScopesString() string {
	s := strings.TrimSpace(string(r.Scopes))
	if s == "" || s == "null" {
		return ""
	}
	if s[0] == '[' {
		var arr []string
		if err := json.Unmarshal(r.Scopes, &arr); err == nil {
			return strings.Join(arr, ",")
		}
	}
	var str string
	if err := json.Unmarshal(r.Scopes, &str); err == nil {
		return str
	}
	return ""
}

type createTokenResp struct {
	Token tokenDTO `json:"token"`
	Plain string   `json:"plain"`
}

func (h *Handler) handleListTokens(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	tokens, err := h.Store.ListTokens(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]tokenDTO, 0, len(tokens))
	for _, t := range tokens {
		out = append(out, toTokenDTO(t))
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) handleCreateToken(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req createTokenReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	plain, t, err := h.Store.CreateToken(r.Context(), u.ID, req.Name, req.ScopesString())
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, createTokenResp{Token: toTokenDTO(t), Plain: plain})
}

func (h *Handler) handleDeleteToken(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	if err := h.Store.DeleteToken(r.Context(), u.ID, id); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func toTokenDTO(t *store.Token) tokenDTO {
	d := tokenDTO{
		ID:        t.ID,
		Name:      t.Name,
		Scopes:    t.Scopes,
		CreatedAt: t.CreatedAt.Format("2006-01-02T15:04:05Z"),
	}
	if t.LastUsedAt != nil {
		s := t.LastUsedAt.Format("2006-01-02T15:04:05Z")
		d.LastUsedAt = &s
	}
	return d
}
