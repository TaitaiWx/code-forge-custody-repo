package http

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/ai"
	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- AI ---

func (h *Handler) handleAIStatus(w http.ResponseWriter, r *http.Request) {
	writeJSON(w, http.StatusOK, map[string]any{
		"enabled": h.ai != nil && h.ai.Enabled(),
		"model":   modelOrEmpty(h.ai),
	})
}

func modelOrEmpty(p *ai.Provider) string {
	if p == nil {
		return ""
	}
	return p.Model()
}

func (h *Handler) handleAIReviewPR(w http.ResponseWriter, r *http.Request) {
	if h.ai == nil || !h.ai.Enabled() {
		writeError(w, http.StatusServiceUnavailable, "AI not configured")
		return
	}
	pr, repo, ok := h.loadPR(w, r)
	if !ok {
		return
	}
	cd, err := h.git.Compare(repo.OwnerUsername, repo.Name, pr.TargetBranch, pr.SourceBranch)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	// Concatenate file diffs into one unified blob for the model.
	var diff strings.Builder
	for _, f := range cd.Files {
		diff.WriteString("diff --git a/" + f.From + " b/" + f.To + "\n")
		diff.WriteString(f.Patch)
		diff.WriteString("\n")
	}
	comments, err := h.ai.ReviewPR(r.Context(), pr.Title, pr.Description, diff.String())
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	// Persist as PR review comments authored by the current user.
	u := auth.FromContext(r.Context())
	out := []reviewDTO{}
	for _, c := range comments {
		body := "**🤖 AI review** [" + c.Severity + "]\n\n" + c.Body
		stored, err := h.store.AddReviewComment(r.Context(), pr.ID, u.ID, c.File, c.Line, "new", body)
		if err != nil {
			continue
		}
		out = append(out, reviewDTO{
			ID: stored.ID, Author: stored.AuthorName, File: stored.File,
			Line: stored.Line, Side: stored.Side, Body: stored.Body,
			CreatedAt: stored.CreatedAt.Format("2006-01-02T15:04:05Z"),
		})
	}
	writeJSON(w, http.StatusOK, map[string]any{"comments": out, "model": h.ai.Model()})
}

type aiExplainReq struct {
	Language string `json:"language"`
	Code     string `json:"code"`
}

func (h *Handler) handleAIExplain(w http.ResponseWriter, r *http.Request) {
	if h.ai == nil || !h.ai.Enabled() {
		writeError(w, http.StatusServiceUnavailable, "AI not configured")
		return
	}
	var req aiExplainReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if len(req.Code) == 0 {
		writeError(w, http.StatusBadRequest, "code required")
		return
	}
	if len(req.Code) > 20000 {
		req.Code = req.Code[:20000] + "\n... (truncated)"
	}
	out, err := h.ai.ExplainCode(r.Context(), req.Language, req.Code)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"explanation": out, "model": h.ai.Model()})
}

func (h *Handler) handleAIDiagnosePipeline(w http.ResponseWriter, r *http.Request) {
	if h.ai == nil || !h.ai.Enabled() {
		writeError(w, http.StatusServiceUnavailable, "AI not configured")
		return
	}
	_, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	pid, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid id")
		return
	}
	pipe, err := h.store.GetPipeline(r.Context(), pid)
	if err != nil {
		writeError(w, http.StatusNotFound, "pipeline not found")
		return
	}
	jobs, _ := h.store.ListJobs(r.Context(), pid)
	var summary strings.Builder
	summary.WriteString("Status: " + pipe.Status + " · Ref: " + pipe.Ref + " · Commit: " + pipe.CommitSHA[:7] + "\n")
	for _, j := range jobs {
		summary.WriteString("- " + j.Name + ": " + j.Status + " (exit " + strconv.Itoa(j.ExitCode) + ")\n")
	}
	// Tail of the first failed job's logs.
	var logTail strings.Builder
	for _, j := range jobs {
		if j.Status == "failure" {
			logs, _ := h.store.ListJobLogs(r.Context(), j.ID, 0)
			start := 0
			if len(logs) > 100 {
				start = len(logs) - 100
			}
			for _, l := range logs[start:] {
				logTail.WriteString("[" + l.Stream + "] " + l.Line + "\n")
			}
			break
		}
	}
	if logTail.Len() == 0 {
		writeError(w, http.StatusBadRequest, "no failed job to diagnose")
		return
	}
	out, err := h.ai.DiagnosePipeline(r.Context(), summary.String(), logTail.String())
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"diagnosis": out, "model": h.ai.Model()})
}

type aiCommitMsgReq struct {
	Diff string `json:"diff"`
}

func (h *Handler) handleAICommitMessage(w http.ResponseWriter, r *http.Request) {
	if h.ai == nil || !h.ai.Enabled() {
		writeError(w, http.StatusServiceUnavailable, "AI not configured")
		return
	}
	var req aiCommitMsgReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	out, err := h.ai.SuggestCommitMessage(r.Context(), req.Diff)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"message": out, "model": h.ai.Model()})
}

// --- Labels ---

type labelDTO struct {
	ID          int64  `json:"id"`
	Name        string `json:"name"`
	Color       string `json:"color"`
	Description string `json:"description"`
}

func toLabelDTO(l *store.Label) labelDTO {
	return labelDTO{ID: l.ID, Name: l.Name, Color: l.Color, Description: l.Description}
}

func (h *Handler) handleListLabels(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	ls, err := h.store.ListLabels(r.Context(), repo.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]labelDTO, 0, len(ls))
	for _, l := range ls {
		out = append(out, toLabelDTO(l))
	}
	writeJSON(w, http.StatusOK, out)
}

type createLabelReq struct {
	Name        string `json:"name"`
	Color       string `json:"color"`
	Description string `json:"description"`
}

func (h *Handler) handleCreateLabel(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	var req createLabelReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	id, err := h.store.CreateLabel(r.Context(), repo.ID, req.Name, req.Color, req.Description)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	writeJSON(w, http.StatusCreated, map[string]any{"id": id})
}

func (h *Handler) handleDeleteLabel(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid id")
		return
	}
	if err := h.store.DeleteLabel(r.Context(), repo.ID, id); err != nil {
		writeError(w, http.StatusNotFound, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

type setLabelsReq struct {
	LabelIDs []int64 `json:"label_ids"`
}

func (h *Handler) handleSetIssueLabels(w http.ResponseWriter, r *http.Request) {
	issue, repo, ok := h.loadIssue(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	var req setLabelsReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.store.SetIssueLabels(r.Context(), issue.ID, req.LabelIDs); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) handleSetPRLabels(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.loadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	var req setLabelsReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.store.SetPRLabels(r.Context(), pr.ID, req.LabelIDs); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

// --- Milestones ---

type milestoneDTO struct {
	ID          int64   `json:"id"`
	Title       string  `json:"title"`
	Description string  `json:"description"`
	State       string  `json:"state"`
	DueAt       *string `json:"due_at,omitempty"`
	CreatedAt   string  `json:"created_at"`
}

func toMilestoneDTO(m *store.Milestone) milestoneDTO {
	d := milestoneDTO{
		ID: m.ID, Title: m.Title, Description: m.Description, State: m.State,
		CreatedAt: m.CreatedAt.Format("2006-01-02T15:04:05Z"),
	}
	if m.DueAt != nil {
		s := m.DueAt.Format("2006-01-02T15:04:05Z")
		d.DueAt = &s
	}
	return d
}

func (h *Handler) handleListMilestones(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	state := r.URL.Query().Get("state")
	ms, err := h.store.ListMilestones(r.Context(), repo.ID, state)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]milestoneDTO, 0, len(ms))
	for _, m := range ms {
		out = append(out, toMilestoneDTO(m))
	}
	writeJSON(w, http.StatusOK, out)
}

type createMilestoneReq struct {
	Title       string `json:"title"`
	Description string `json:"description"`
	DueAt       string `json:"due_at"` // RFC3339 or empty
}

func (h *Handler) handleCreateMilestone(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	var req createMilestoneReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	var dueAt *time.Time
	if req.DueAt != "" {
		if t, err := time.Parse(time.RFC3339, req.DueAt); err == nil {
			dueAt = &t
		}
	}
	id, err := h.store.CreateMilestone(r.Context(), repo.ID, req.Title, req.Description, dueAt)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	writeJSON(w, http.StatusCreated, map[string]any{"id": id})
}

// --- Reviewers ---

type reviewerDTO struct {
	UserID    int64   `json:"user_id"`
	Username  string  `json:"username"`
	State     string  `json:"state"`
	DecidedAt *string `json:"decided_at,omitempty"`
}

func (h *Handler) handleListReviewers(w http.ResponseWriter, r *http.Request) {
	pr, _, ok := h.loadPR(w, r)
	if !ok {
		return
	}
	rs, err := h.store.ListReviewers(r.Context(), pr.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]reviewerDTO, 0, len(rs))
	for _, rv := range rs {
		d := reviewerDTO{UserID: rv.UserID, Username: rv.Username, State: rv.State}
		if rv.DecidedAt != nil {
			s := rv.DecidedAt.Format("2006-01-02T15:04:05Z")
			d.DecidedAt = &s
		}
		out = append(out, d)
	}
	writeJSON(w, http.StatusOK, out)
}

type requestReviewerReq struct {
	Username string `json:"username"`
}

func (h *Handler) handleRequestReviewer(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.loadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	var req requestReviewerReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	rev, err := h.store.GetUserByUsername(r.Context(), req.Username)
	if err != nil {
		writeError(w, http.StatusNotFound, "user not found")
		return
	}
	if err := h.store.RequestReviewer(r.Context(), pr.ID, rev.ID); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.store.Notify(r.Context(), rev.ID, &repo.ID, "review_requested",
		"Review requested on PR #"+strconv.Itoa(pr.Number)+": "+pr.Title,
		"/"+repo.OwnerUsername+"/"+repo.Name+"/prs/"+strconv.Itoa(pr.Number))
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) handleRemoveReviewer(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.loadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	uid, err := strconv.ParseInt(chi.URLParam(r, "user_id"), 10, 64)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid user_id")
		return
	}
	if err := h.store.RemoveReviewer(r.Context(), pr.ID, uid); err != nil {
		writeError(w, http.StatusNotFound, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

type reviewActionReq struct {
	Action string `json:"action"` // "approve" | "request_changes"
}

func (h *Handler) handleReviewerAction(w http.ResponseWriter, r *http.Request) {
	pr, _, ok := h.loadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	var req reviewActionReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	state := "approved"
	if req.Action == "request_changes" {
		state = "changes_requested"
	}
	if err := h.store.SetReviewerState(r.Context(), pr.ID, u.ID, state); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

// --- CI secrets ---

type secretDTO struct {
	ID        int64  `json:"id"`
	Name      string `json:"name"`
	UpdatedAt string `json:"updated_at"`
}

func (h *Handler) handleListSecrets(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanAdminRepo(repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "admin only")
		return
	}
	ss, err := h.store.ListSecrets(r.Context(), repo.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]secretDTO, 0, len(ss))
	for _, s := range ss {
		out = append(out, secretDTO{ID: s.ID, Name: s.Name, UpdatedAt: s.UpdatedAt.Format("2006-01-02T15:04:05Z")})
	}
	writeJSON(w, http.StatusOK, out)
}

type putSecretReq struct {
	Name  string `json:"name"`
	Value string `json:"value"`
}

func (h *Handler) handlePutSecret(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanAdminRepo(repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "admin only")
		return
	}
	var req putSecretReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if !validSecretName(req.Name) {
		writeError(w, http.StatusBadRequest, "name must be UPPER_SNAKE_CASE")
		return
	}
	if h.secretKey == nil {
		writeError(w, http.StatusServiceUnavailable, "secret key not configured")
		return
	}
	enc, err := store.EncryptSecret(h.secretKey, req.Value)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	id, err := h.store.PutSecret(r.Context(), repo.ID, req.Name, enc)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"id": id})
}

func (h *Handler) handleDeleteSecret(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanAdminRepo(repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "admin only")
		return
	}
	name := chi.URLParam(r, "secret_name")
	if err := h.store.DeleteSecret(r.Context(), repo.ID, name); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			writeError(w, http.StatusNotFound, "not found")
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func validSecretName(name string) bool {
	if name == "" || len(name) > 64 {
		return false
	}
	for _, c := range name {
		switch {
		case c >= 'A' && c <= 'Z', c >= '0' && c <= '9', c == '_':
		default:
			return false
		}
	}
	return true
}

// --- Watch + Notifications ---

func (h *Handler) handleWatchStatus(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	uid := int64(0)
	if u != nil {
		uid = u.ID
	}
	writeJSON(w, http.StatusOK, map[string]any{"watching": h.store.IsWatching(r.Context(), uid, repo.ID)})
}

func (h *Handler) handleWatch(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if err := h.store.Watch(r.Context(), u.ID, repo.ID); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"watching": true})
}

func (h *Handler) handleUnwatch(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if err := h.store.Unwatch(r.Context(), u.ID, repo.ID); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"watching": false})
}

func (h *Handler) handleListNotifications(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	unreadOnly := r.URL.Query().Get("unread") == "1"
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	ns, err := h.store.ListNotifications(r.Context(), u.ID, unreadOnly, limit)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]map[string]any, 0, len(ns))
	for _, n := range ns {
		row := map[string]any{
			"id": n.ID, "kind": n.Kind, "summary": n.Summary, "url": n.URL,
			"created_at": n.CreatedAt.Format("2006-01-02T15:04:05Z"),
			"read_at":    nil,
		}
		if n.ReadAt != nil {
			row["read_at"] = n.ReadAt.Format("2006-01-02T15:04:05Z")
		}
		if n.RepoID != nil {
			row["repo_id"] = *n.RepoID
		}
		out = append(out, row)
	}
	writeJSON(w, http.StatusOK, out)
}

func (h *Handler) handleUnreadCount(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	writeJSON(w, http.StatusOK, map[string]any{"unread": h.store.UnreadNotificationCount(r.Context(), u.ID)})
}

func (h *Handler) handleMarkRead(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid id")
		return
	}
	if err := h.store.MarkNotificationRead(r.Context(), u.ID, id); err != nil {
		writeError(w, http.StatusNotFound, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) handleMarkAllRead(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if err := h.store.MarkAllNotificationsRead(r.Context(), u.ID); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}
