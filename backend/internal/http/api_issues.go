package http

import (
	"context"
	"encoding/json"
	"net/http"
	"strconv"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/store"
)

type issueDTO struct {
	ID          int64   `json:"id"`
	Number      int     `json:"number"`
	Title       string  `json:"title"`
	Description string  `json:"description"`
	State       string  `json:"state"`
	Author      string  `json:"author"`
	CreatedAt   string  `json:"created_at"`
	UpdatedAt   string  `json:"updated_at"`
	ClosedAt    *string `json:"closed_at,omitempty"`
}

func toIssueDTO(i *store.Issue) issueDTO {
	d := issueDTO{
		ID: i.ID, Number: i.Number, Title: i.Title, Description: i.Description,
		State: i.State, Author: i.AuthorName,
		CreatedAt: i.CreatedAt.Format("2006-01-02T15:04:05Z"),
		UpdatedAt: i.UpdatedAt.Format("2006-01-02T15:04:05Z"),
	}
	if i.ClosedAt != nil {
		s := i.ClosedAt.Format("2006-01-02T15:04:05Z")
		d.ClosedAt = &s
	}
	return d
}

func (h *Handler) handleListIssues(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	state := r.URL.Query().Get("state")
	if state == "" {
		state = "open"
	}
	is, err := h.store.ListIssues(r.Context(), repo.ID, state)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]issueDTO, 0, len(is))
	for _, i := range is {
		out = append(out, toIssueDTO(i))
	}
	writeJSON(w, http.StatusOK, out)
}

type createIssueReq struct {
	Title       string `json:"title"`
	Description string `json:"description"`
}

func (h *Handler) handleCreateIssue(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	var req createIssueReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	issue, err := h.store.CreateIssue(r.Context(), repo.ID, u.ID, req.Title, req.Description)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	go h.events.Emit(context.Background(), repo.ID, "issue.opened", map[string]any{
		"issue": toIssueDTO(issue),
		"repo":  map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
	})
	writeJSON(w, http.StatusCreated, toIssueDTO(issue))
}

func (h *Handler) handleGetIssue(w http.ResponseWriter, r *http.Request) {
	issue, _, ok := h.loadIssue(w, r)
	if !ok {
		return
	}
	writeJSON(w, http.StatusOK, toIssueDTO(issue))
}

func (h *Handler) handleListIssueComments(w http.ResponseWriter, r *http.Request) {
	issue, _, ok := h.loadIssue(w, r)
	if !ok {
		return
	}
	cs, err := h.store.ListIssueComments(r.Context(), issue.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]prCommentDTO, 0, len(cs))
	for _, c := range cs {
		out = append(out, prCommentDTO{
			ID: c.ID, Author: c.AuthorName, Body: c.Body,
			CreatedAt: c.CreatedAt.Format("2006-01-02T15:04:05Z"),
		})
	}
	writeJSON(w, http.StatusOK, out)
}

func (h *Handler) handleAddIssueComment(w http.ResponseWriter, r *http.Request) {
	issue, _, ok := h.loadIssue(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	var req addCommentReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	c, err := h.store.AddIssueComment(r.Context(), issue.ID, u.ID, req.Body)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	if h.notify != nil {
		urlPath := "/" + chi.URLParam(r, "owner") + "/" + chi.URLParam(r, "name") + "/issues/" + strconv.Itoa(issue.Number)
		summary := u.Username + " commented on issue #" + strconv.Itoa(issue.Number) + ": " + truncate(req.Body, 80)
		repoID := issue.RepoID
		go h.notify.NotifyMentions(context.Background(), req.Body, &repoID, "mention", summary, urlPath, u.ID)
	}
	writeJSON(w, http.StatusCreated, prCommentDTO{
		ID: c.ID, Author: c.AuthorName, Body: c.Body,
		CreatedAt: c.CreatedAt.Format("2006-01-02T15:04:05Z"),
	})
}

type issueActionReq struct {
	Action string `json:"action"` // "close" | "reopen"
}

func (h *Handler) handleIssueAction(w http.ResponseWriter, r *http.Request) {
	issue, repo, ok := h.loadIssue(w, r)
	if !ok {
		return
	}
	var req issueActionReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	switch req.Action {
	case "close":
		if err := h.store.UpdateIssueState(r.Context(), issue.ID, "closed"); err != nil {
			writeError(w, http.StatusInternalServerError, err.Error())
			return
		}
		go h.events.Emit(context.Background(), repo.ID, "issue.closed", map[string]any{
			"issue": toIssueDTO(issue),
			"repo":  map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
		})
	case "reopen":
		if err := h.store.UpdateIssueState(r.Context(), issue.ID, "open"); err != nil {
			writeError(w, http.StatusInternalServerError, err.Error())
			return
		}
	default:
		writeError(w, http.StatusBadRequest, "unknown action")
		return
	}
	out, _ := h.store.GetIssueByID(r.Context(), issue.ID)
	writeJSON(w, http.StatusOK, toIssueDTO(out))
}

func (h *Handler) loadIssue(w http.ResponseWriter, r *http.Request) (*store.Issue, *store.Repo, bool) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return nil, nil, false
	}
	num, err := strconv.Atoi(chi.URLParam(r, "number"))
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid number")
		return nil, nil, false
	}
	issue, err := h.store.GetIssue(r.Context(), repo.ID, num)
	if err != nil {
		writeError(w, http.StatusNotFound, "issue not found")
		return nil, nil, false
	}
	return issue, repo, true
}
