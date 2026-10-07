package http

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/ai"
	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// ---------- Admin: per-user actions ----------

func (h *Handler) handleAdminResetPassword(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	username := chi.URLParam(r, "username")
	u, err := h.Store.GetUserByUsername(r.Context(), username)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "user not found")
		return
	}
	pw := randomPassword()
	if err := h.Store.SetUserPassword(r.Context(), u.ID, pw); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Store.RecordActivity(r.Context(), 0, auth.FromContext(r.Context()).ID,
		"admin.reset_password", map[string]any{"target": username})
	h.Audit(r, "user.reset_password", "user", u.ID, username, nil)
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"username":           username,
		"generated_password": pw,
	})
}

type adminToggleAdminReq struct {
	Admin bool `json:"admin"`
}

func (h *Handler) handleAdminToggleAdmin(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	username := chi.URLParam(r, "username")
	u, err := h.Store.GetUserByUsername(r.Context(), username)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "user not found")
		return
	}
	var req adminToggleAdminReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.Store.SetUserAdmin(r.Context(), u.ID, req.Admin); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	h.Store.RecordActivity(r.Context(), 0, auth.FromContext(r.Context()).ID,
		"admin.set_admin", map[string]any{"target": username, "admin": req.Admin})
	h.Audit(r, "user.set_admin", "user", u.ID, username, map[string]any{"admin": req.Admin})
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"username": username, "is_admin": req.Admin})
}

func (h *Handler) handleAdminDisableTOTP(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	username := chi.URLParam(r, "username")
	u, err := h.Store.GetUserByUsername(r.Context(), username)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "user not found")
		return
	}
	if err := h.Store.DisableTOTP(r.Context(), u.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Store.RecordActivity(r.Context(), 0, auth.FromContext(r.Context()).ID,
		"admin.disable_totp", map[string]any{"target": username})
	h.Audit(r, "user.disable_2fa", "user", u.ID, username, nil)
	w.WriteHeader(http.StatusNoContent)
}

// ---------- User search (autocomplete for reviewers / collaborators) ----------

type userSearchHit struct {
	Username string `json:"username"`
	Email    string `json:"email"`
	IsAdmin  bool   `json:"is_admin"`
}

func (h *Handler) handleUserSearch(w http.ResponseWriter, r *http.Request) {
	q := strings.TrimSpace(r.URL.Query().Get("q"))
	if q == "" {
		httpx.WriteJSON(w, http.StatusOK, []userSearchHit{})
		return
	}
	users, err := h.Store.SearchUsers(r.Context(), q, 10)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]userSearchHit, 0, len(users))
	for _, u := range users {
		out = append(out, userSearchHit{Username: u.Username, Email: u.Email, IsAdmin: u.IsAdmin})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

// ---------- AI codebase Q&A (the differentiator) ----------
//
// User asks a free-form question; we run FTS over the repo's indexed files,
// take the top N hits, and feed them to the LLM as grounding. The LLM is
// instructed to ONLY use the provided excerpts (RAG-style) and to say "I
// don't know" when the answer isn't in the index.

type askReq struct {
	Question string `json:"question"`
	Ref      string `json:"ref,omitempty"` // defaults to default branch
}

type askResp struct {
	Answer  string          `json:"answer"`
	Sources []askRespSource `json:"sources"`
	Model   string          `json:"model"`
}

type askRespSource struct {
	Path    string `json:"path"`
	Snippet string `json:"snippet"`
}

func (h *Handler) handleRepoAsk(w http.ResponseWriter, r *http.Request) {
	if h.AI == nil || !h.AI.Enabled() {
		httpx.WriteError(w, http.StatusServiceUnavailable, "AI provider not configured on this instance")
		return
	}
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	var req askReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	q := strings.TrimSpace(req.Question)
	if q == "" {
		httpx.WriteError(w, http.StatusBadRequest, "question is empty")
		return
	}
	if len(q) > 1000 {
		q = q[:1000]
	}
	ref := req.Ref
	if ref == "" {
		ref = repo.DefaultBranch
	}

	// Retrieval: top-5 FTS5 hits + their first 4KB. Words that look like
	// code identifiers (CamelCase, snake_case) make the best query terms.
	hits, err := h.Store.SearchFilesInRepo(r.Context(), repo.ID, ref, extractKeywords(q), 5, 4000)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}

	// Build the grounded prompt.
	var b strings.Builder
	b.WriteString("You are answering a question about a software project. ")
	b.WriteString("Use ONLY the excerpts below as evidence. ")
	b.WriteString("Cite file paths inline with backticks. ")
	b.WriteString("If the excerpts don't contain the answer, say so plainly.\n\n")
	if len(hits) == 0 {
		b.WriteString("(No matching files were found in the index for this question.)\n\n")
	} else {
		for _, h := range hits {
			fmt.Fprintf(&b, "--- %s ---\n%s\n\n", h.Path, h.Body)
		}
	}
	b.WriteString("Question: ")
	b.WriteString(q)

	ctx, cancel := context.WithTimeout(r.Context(), 60*time.Second)
	defer cancel()
	answer, err := h.AI.Chat(ctx, []ai.Message{
		{Role: "system", Content: "You answer software-engineering questions strictly grounded in the user-supplied code excerpts. When the answer is not in the excerpts, reply: 'I can't find that in this repo.'"},
		{Role: "user", Content: b.String()},
	})
	if err != nil {
		httpx.WriteError(w, http.StatusBadGateway, err.Error())
		return
	}

	sources := make([]askRespSource, 0, len(hits))
	for _, h := range hits {
		sources = append(sources, askRespSource{Path: h.Path, Snippet: h.Snippet})
	}
	httpx.WriteJSON(w, http.StatusOK, askResp{Answer: answer, Sources: sources, Model: h.AI.Model()})

	// Activity audit (light — useful when AI cost matters).
	if u := auth.FromContext(r.Context()); u != nil {
		h.Store.RecordActivity(r.Context(), repo.ID, u.ID, "ai.ask", map[string]any{"q_len": len(q), "hits": len(hits)})
	}
	_ = store.SearchHit{} // keep store import (RepoFileHit is used elsewhere)
}

// extractKeywords pulls out things that look like identifiers from a natural
// language question. "Where is the login handler in JWT auth?" → "login handler JWT auth".
// Falls back to the original string.
func extractKeywords(q string) string {
	stop := map[string]bool{
		"where": true, "is": true, "the": true, "are": true, "what": true, "how": true, "do": true,
		"does": true, "a": true, "an": true, "in": true, "on": true, "of": true, "to": true, "for": true,
		"and": true, "or": true, "not": true, "this": true, "that": true, "i": true, "you": true,
		"我": true, "你": true, "在": true, "的": true, "是": true, "什么": true, "怎么": true, "如何": true,
		"哪里": true, "哪个": true, "处理": true, "实现": true, "代码": true,
	}
	fields := strings.FieldsFunc(q, func(r rune) bool {
		return !((r >= 'a' && r <= 'z') || (r >= 'A' && r <= 'Z') || (r >= '0' && r <= '9') ||
			r == '_' || r == '-' || (r >= 0x4E00 && r <= 0x9FFF))
	})
	out := make([]string, 0, len(fields))
	for _, f := range fields {
		lc := strings.ToLower(f)
		if len(f) < 2 || stop[lc] {
			continue
		}
		out = append(out, f)
	}
	if len(out) == 0 {
		return q
	}
	// Use FTS5 OR — recall is more important than precision for RAG retrieval.
	return strings.Join(out, " OR ")
}
