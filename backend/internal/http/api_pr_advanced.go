package http

import (
	"context"
	"encoding/json"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/spdx"
	"github.com/fengwenxuan/forged/internal/store"
)

// =============================================================================
// Repo topics
// =============================================================================

func (h *Handler) handleListRepoTopics(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	topics, err := h.store.ListRepoTopics(r.Context(), repo.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if topics == nil {
		topics = []string{}
	}
	writeJSON(w, http.StatusOK, map[string]any{"topics": topics})
}

type setTopicsReq struct {
	Topics []string `json:"topics"`
}

func (h *Handler) handleSetRepoTopics(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	var req setTopicsReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.store.SetRepoTopics(r.Context(), repo.ID, req.Topics); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	topics, _ := h.store.ListRepoTopics(r.Context(), repo.ID)
	u := auth.FromContext(r.Context())
	h.audit(r, "repo.topics.set", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"topics": topics, "actor": u.Username})
	writeJSON(w, http.StatusOK, map[string]any{"topics": topics})
}

// /api/topics/popular — public list for explore/search.
func (h *Handler) handlePopularTopics(w http.ResponseWriter, r *http.Request) {
	limit := atoiDefault(r.URL.Query().Get("limit"), 30)
	out, err := h.store.PopularTopics(r.Context(), limit)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if out == nil {
		out = []store.TopicCount{}
	}
	writeJSON(w, http.StatusOK, out)
}

// /api/topics/{topic} — list public repos by topic.
func (h *Handler) handleReposByTopic(w http.ResponseWriter, r *http.Request) {
	topic := chi.URLParam(r, "topic")
	limit := atoiDefault(r.URL.Query().Get("limit"), 50)
	repos, err := h.store.ListReposByTopic(r.Context(), topic, limit)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]map[string]any, 0, len(repos))
	for _, r := range repos {
		out = append(out, map[string]any{
			"id": r.ID, "owner": r.OwnerUsername, "name": r.Name,
			"description": r.Description, "updated_at": r.UpdatedAt,
		})
	}
	writeJSON(w, http.StatusOK, out)
}

// =============================================================================
// License (auto-detected via push hook; this is the read API + a manual refresh)
// =============================================================================

func (h *Handler) handleGetRepoLicense(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	spdxID, path, err := h.store.GetRepoLicense(r.Context(), repo.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"spdx": spdxID, "path": path})
}

// /api/repos/{owner}/{name}/license/refresh — force a re-detect (e.g. after editing LICENSE).
func (h *Handler) handleRefreshRepoLicense(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	spdxID, path, _ := h.detectLicenseAt(repo, repo.DefaultBranch)
	if err := h.store.SetRepoLicense(r.Context(), repo.ID, spdxID, path); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"spdx": spdxID, "path": path})
}

// detectLicenseAt is the shared detector used by both the manual endpoint and
// the push hook. Returns (spdx, path, content). All empty if no LICENSE.
func (h *Handler) detectLicenseAt(repo *store.Repo, ref string) (string, string, []byte) {
	if ref == "" {
		ref = repo.DefaultBranch
	}
	path, body, err := h.git.FindLicenseFile(repo.OwnerUsername, repo.Name, ref)
	if err != nil || path == "" {
		return "", "", nil
	}
	return spdx.Detect(body), path, body
}

// =============================================================================
// Contributors
// =============================================================================

func (h *Handler) handleListContributors(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	limit := atoiDefault(r.URL.Query().Get("limit"), 100)
	out, err := h.store.ListContributors(r.Context(), repo.ID, limit)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if out == nil {
		out = []store.Contributor{}
	}
	writeJSON(w, http.StatusOK, out)
}

// /api/repos/{owner}/{name}/contributors/refresh — re-aggregate from git log.
func (h *Handler) handleRefreshContributors(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	if err := h.refreshContributorsForRepo(r, repo); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out, _ := h.store.ListContributors(r.Context(), repo.ID, 200)
	writeJSON(w, http.StatusOK, out)
}

func (h *Handler) refreshContributorsForRepo(r *http.Request, repo *store.Repo) error {
	if empty, _ := h.git.IsEmpty(repo.OwnerUsername, repo.Name); empty {
		return nil
	}
	agg, err := h.git.AggregateContributors(repo.OwnerUsername, repo.Name, repo.DefaultBranch, 50000)
	if err != nil {
		return err
	}
	rows := make([]store.Contributor, 0, len(agg))
	for _, a := range agg {
		rows = append(rows, store.Contributor{
			Email:    a.Email,
			Name:     a.Name,
			Commits:  a.Commits,
			LastSeen: a.LastSeen,
		})
	}
	return h.store.ReplaceContributors(r.Context(), repo.ID, rows)
}

// =============================================================================
// Global activity timeline
// =============================================================================

func (h *Handler) handleGlobalActivity(w http.ResponseWriter, r *http.Request) {
	limit := atoiDefault(r.URL.Query().Get("limit"), 50)
	rows, err := h.store.ListGlobalActivity(r.Context(), limit)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if rows == nil {
		rows = []store.GlobalActivityRow{}
	}
	writeJSON(w, http.StatusOK, rows)
}

// =============================================================================
// Issue / PR templates (parse on demand from .github/ + ISSUE_TEMPLATE/)
// =============================================================================

type templateInfo struct {
	Name     string `json:"name"`
	Title    string `json:"title,omitempty"`
	Body     string `json:"body"`
	Filename string `json:"filename"`
}

// /api/repos/{owner}/{name}/templates/issue — list available issue templates.
func (h *Handler) handleListIssueTemplates(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	out := h.scanIssueTemplates(repo)
	writeJSON(w, http.StatusOK, out)
}

// /api/repos/{owner}/{name}/templates/pr — return the single PR template if any.
func (h *Handler) handleGetPRTemplate(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	for _, p := range []string{
		".github/PULL_REQUEST_TEMPLATE.md",
		".github/pull_request_template.md",
		"PULL_REQUEST_TEMPLATE.md",
		"docs/PULL_REQUEST_TEMPLATE.md",
	} {
		if body, found := h.git.FindFile(repo.OwnerUsername, repo.Name, repo.DefaultBranch, p); found {
			writeJSON(w, http.StatusOK, templateInfo{Name: "default", Body: string(body), Filename: p})
			return
		}
	}
	writeJSON(w, http.StatusOK, nil)
}

func (h *Handler) scanIssueTemplates(repo *store.Repo) []templateInfo {
	out := []templateInfo{}
	// Single-file templates first.
	for _, p := range []string{
		".github/ISSUE_TEMPLATE.md",
		".github/issue_template.md",
		"ISSUE_TEMPLATE.md",
	} {
		if body, found := h.git.FindFile(repo.OwnerUsername, repo.Name, repo.DefaultBranch, p); found {
			out = append(out, templateInfo{Name: "default", Body: string(body), Filename: p})
		}
	}
	// Directory of templates: .github/ISSUE_TEMPLATE/*.md
	for _, dir := range []string{".github/ISSUE_TEMPLATE", ".github/issue_template"} {
		for _, name := range h.git.ListDir(repo.OwnerUsername, repo.Name, repo.DefaultBranch, dir) {
			lower := strings.ToLower(name)
			if !strings.HasSuffix(lower, ".md") && !strings.HasSuffix(lower, ".markdown") {
				continue
			}
			body, found := h.git.FindFile(repo.OwnerUsername, repo.Name, repo.DefaultBranch, dir+"/"+name)
			if !found {
				continue
			}
			info := templateInfo{Filename: dir + "/" + name, Body: string(body)}
			info.Name, info.Title = parseTemplateFrontmatter(body)
			if info.Name == "" {
				info.Name = strings.TrimSuffix(name, ".md")
			}
			out = append(out, info)
		}
	}
	return out
}

// parseTemplateFrontmatter handles the leading YAML block GitHub uses to give
// templates a display name + default title. Very forgiving: returns "" on parse
// errors so the body still renders.
func parseTemplateFrontmatter(body []byte) (name, title string) {
	s := string(body)
	if !strings.HasPrefix(s, "---") {
		return "", ""
	}
	end := strings.Index(s[3:], "\n---")
	if end < 0 {
		return "", ""
	}
	header := s[3 : 3+end]
	for _, line := range strings.Split(header, "\n") {
		line = strings.TrimSpace(line)
		if i := strings.Index(line, ":"); i > 0 {
			key := strings.ToLower(strings.TrimSpace(line[:i]))
			val := strings.Trim(strings.TrimSpace(line[i+1:]), `"'`)
			switch key {
			case "name":
				name = val
			case "title":
				title = val
			}
		}
	}
	return name, title
}

// =============================================================================
// Cross-fork PR: list compatible source repos (forks of this repo) for the
// "compare across forks" UI.
// =============================================================================

func (h *Handler) handleListForkSources(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	// Source candidates: this repo + all forks of it (or, if this IS a fork,
	// the parent + the parent's forks).
	rootID := repo.ID
	if repo.ParentID != nil {
		rootID = *repo.ParentID
	}
	root, err := h.store.GetRepoByID(r.Context(), rootID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	forks, _ := h.store.ListForksOfRepo(r.Context(), rootID)
	out := []map[string]any{
		{"id": root.ID, "owner": root.OwnerUsername, "name": root.Name, "is_root": true},
	}
	viewer := auth.FromContext(r.Context())
	for _, f := range forks {
		// Hide private forks unless the viewer can see them.
		if f.IsPrivate {
			if viewer == nil {
				continue
			}
			if !h.store.CanWrite(r.Context(), f, viewer.ID, viewer.IsAdmin) && f.OwnerID != viewer.ID {
				continue
			}
		}
		out = append(out, map[string]any{
			"id": f.ID, "owner": f.OwnerUsername, "name": f.Name, "is_root": false,
		})
	}
	writeJSON(w, http.StatusOK, out)
}

type crossForkPRReq struct {
	Title        string `json:"title"`
	Description  string `json:"description"`
	SourceOwner  string `json:"source_owner"`
	SourceName   string `json:"source_name"`
	SourceBranch string `json:"source_branch"`
	TargetBranch string `json:"target_branch"`
}

// POST /api/repos/{owner}/{name}/cross-fork-prs — create a PR whose head ref
// lives in a different repo (the source must be a fork that shares lineage
// with the target).
func (h *Handler) handleCreateCrossForkPR(w http.ResponseWriter, r *http.Request) {
	target, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if u == nil {
		writeError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	var req crossForkPRReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.SourceOwner == "" || req.SourceName == "" || req.SourceBranch == "" {
		writeError(w, http.StatusBadRequest, "source_owner + source_name + source_branch required")
		return
	}
	if req.TargetBranch == "" {
		req.TargetBranch = target.DefaultBranch
	}
	source, err := h.store.GetRepo(r.Context(), req.SourceOwner, req.SourceName)
	if err != nil || h.store.IsRepoDeleted(r.Context(), source.ID) {
		writeError(w, http.StatusNotFound, "source repo not found")
		return
	}
	// Authorization: caller must be able to read the source.
	if source.IsPrivate {
		if !h.store.CanWrite(r.Context(), source, u.ID, u.IsAdmin) && source.OwnerID != u.ID {
			writeError(w, http.StatusForbidden, "no read access to source repo")
			return
		}
	}
	// Lineage check: source and target must share a root.
	if !sharesLineage(r.Context(), h.store, source, target) {
		writeError(w, http.StatusBadRequest, "source repo is not a fork of target (or its parent)")
		return
	}
	// Fetch source branch into target as refs/forks/<sourceID>/<branch>.
	destRef := h.git.ForkRefNameFor(source.ID, req.SourceBranch)
	if err := h.git.FetchFromRepo(target.OwnerUsername, target.Name,
		source.OwnerUsername, source.Name, req.SourceBranch, destRef); err != nil {
		writeError(w, http.StatusBadRequest, "fetch source branch: "+err.Error())
		return
	}
	// Validate the resulting ref exists + we have a real diff.
	if _, err := h.git.Compare(target.OwnerUsername, target.Name, req.TargetBranch, destRef); err != nil {
		writeError(w, http.StatusBadRequest, "compare across forks: "+err.Error())
		return
	}
	pr, err := h.store.CreatePR(r.Context(), target.ID, u.ID, req.Title, req.Description, destRef, req.TargetBranch)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	if err := h.store.SetPRSourceRepo(r.Context(), pr.ID, source.ID); err != nil {
		// Best-effort: PR was created, just log.
		writeJSON(w, http.StatusCreated, map[string]any{
			"pr_id": pr.ID, "warning": "source_repo_id not set: " + err.Error(),
		})
		return
	}
	h.audit(r, "pr.cross_fork_open", "repo", target.ID,
		target.OwnerUsername+"/"+target.Name,
		map[string]any{
			"source": source.OwnerUsername + "/" + source.Name + ":" + req.SourceBranch,
			"target": req.TargetBranch, "pr_number": pr.Number,
		})
	writeJSON(w, http.StatusCreated, map[string]any{
		"id": pr.ID, "number": pr.Number, "head_ref": destRef,
		"source_repo": map[string]any{"id": source.ID, "owner": source.OwnerUsername, "name": source.Name},
	})
}

// sharesLineage returns true if a and b are forks of the same root, or one is
// the root of the other. Walks parent_id chains shallowly (max 3 hops).
func sharesLineage(ctx context.Context, st *store.Store, a, b *store.Repo) bool {
	rootOf := func(r *store.Repo) int64 {
		cur := r
		for i := 0; i < 3; i++ {
			if cur.ParentID == nil {
				return cur.ID
			}
			next, err := st.GetRepoByID(ctx, *cur.ParentID)
			if err != nil {
				return cur.ID
			}
			cur = next
		}
		return cur.ID
	}
	return rootOf(a) == rootOf(b)
}

// =============================================================================
// Audit log (admin-only viewer)
// =============================================================================

func (h *Handler) handleListAuditEvents(w http.ResponseWriter, r *http.Request) {
	if !h.requireAdmin(w, r) {
		return
	}
	q := r.URL.Query()
	f := store.AuditFilter{
		Action:     q.Get("action"),
		ActorID:    int64(atoiDefault(q.Get("actor_id"), 0)),
		TargetType: q.Get("target_type"),
		TargetID:   int64(atoiDefault(q.Get("target_id"), 0)),
		Limit:      atoiDefault(q.Get("limit"), 100),
		Cursor:     int64(atoiDefault(q.Get("cursor"), 0)),
	}
	if v := q.Get("since"); v != "" {
		if t, err := time.Parse(time.RFC3339, v); err == nil {
			f.Since = t
		}
	}
	if v := q.Get("until"); v != "" {
		if t, err := time.Parse(time.RFC3339, v); err == nil {
			f.Until = t
		}
	}
	rows, err := h.store.ListAuditEvents(r.Context(), f)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if rows == nil {
		rows = []store.AuditEvent{}
	}
	writeJSON(w, http.StatusOK, rows)
}

// audit is a convenience helper used across handlers to record an event.
// Records to the local audit_events table AND fans out to configured sinks
// (file / syslog / webhook) via auditSink. Both are best-effort; never blocks.
func (h *Handler) audit(r *http.Request, action, targetType string, targetID int64, targetName string, detail map[string]any) {
	u := auth.FromContext(r.Context())
	var actorID int64
	var actorName string
	if u != nil {
		actorID = u.ID
		actorName = u.Username
	}
	var detailJSON string
	if detail != nil {
		if b, err := json.Marshal(detail); err == nil {
			detailJSON = string(b)
		}
	}
	ev := store.AuditEvent{
		TS:      time.Now().UTC(),
		ActorID: actorID, ActorName: actorName,
		Action:     action,
		TargetType: targetType, TargetID: targetID, TargetName: targetName,
		IP: clientIPSafe(r), UserAgent: r.UserAgent(),
		Detail: detailJSON,
	}
	h.store.RecordAudit(r.Context(), ev)
	if h.auditSink != nil {
		h.auditSink.Emit(ev)
	}
}

// =============================================================================
// Push-hook refresh: re-detect license + recompute contributors after each
// push. Called by the existing push hook chain (see git.go / ssh server).
// =============================================================================

// RefreshAfterPush is exported so the push-hook closures in cmd/forged/servers.go
// (HTTP smart-protocol + SSH) can call it without import cycles.
func (h *Handler) RefreshAfterPush(repoID int64) {
	repo, err := h.store.GetRepoByID(contextBackground(), repoID)
	if err != nil {
		return
	}
	if empty, _ := h.git.IsEmpty(repo.OwnerUsername, repo.Name); empty {
		return
	}
	// License
	spdxID, path, _ := h.detectLicenseAt(repo, repo.DefaultBranch)
	_ = h.store.SetRepoLicense(contextBackground(), repo.ID, spdxID, path)
	// Contributors (best-effort, bounded by AggregateContributors cap)
	if agg, err := h.git.AggregateContributors(repo.OwnerUsername, repo.Name, repo.DefaultBranch, 50000); err == nil {
		rows := make([]store.Contributor, 0, len(agg))
		for _, a := range agg {
			rows = append(rows, store.Contributor{
				Email: a.Email, Name: a.Name, Commits: a.Commits, LastSeen: a.LastSeen,
			})
		}
		_ = h.store.ReplaceContributors(contextBackground(), repo.ID, rows)
	}
}

// helpers

func atoiDefault(s string, def int) int {
	if s == "" {
		return def
	}
	n, err := strconv.Atoi(s)
	if err != nil {
		return def
	}
	return n
}

func clientIPSafe(r *http.Request) string {
	if ip := r.Header.Get("X-Forwarded-For"); ip != "" {
		if i := strings.Index(ip, ","); i >= 0 {
			ip = ip[:i]
		}
		return strings.TrimSpace(ip)
	}
	return strings.SplitN(r.RemoteAddr, ":", 2)[0]
}

func contextBackground() context.Context { return context.Background() }
