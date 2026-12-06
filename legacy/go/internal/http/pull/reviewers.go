package pull

import (
	"encoding/json"
	"net/http"
	"strconv"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// --- Reviewers ---

type reviewerDTO struct {
	UserID    int64   `json:"user_id"`
	Username  string  `json:"username"`
	State     string  `json:"state"`
	DecidedAt *string `json:"decided_at,omitempty"`
	Stale     bool    `json:"stale,omitempty"`
}

func (h *Handler) ListReviewers(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	rs, err := h.Store.ListReviewers(r.Context(), pr.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	protection, err := h.Store.MatchProtection(r.Context(), repo.ID, pr.TargetBranch)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not verify branch protection")
		return
	}
	enforceHead := pr.SourceRepoID != 0 || protection != nil &&
		(protection.RequireCodeownerReview || protection.DismissStaleOnPush || protection.RequiredApprovals > 0)
	if !enforceHead && repo.OrgID != nil {
		minimum, err := h.OrganizationApprovalMinimum(r.Context(), repo, pr.TargetBranch)
		if err != nil {
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not verify the organization approval policy")
			return
		}
		enforceHead = minimum > 0
	}
	var head string
	if enforceHead && len(rs) != 0 {
		head = h.reviewHead(repo, pr)
	}
	out := make([]reviewerDTO, 0, len(rs))
	for _, rv := range rs {
		d := reviewerDTO{UserID: rv.UserID, Username: rv.Username, State: rv.State}
		if enforceHead && rv.State != "pending" && (head == "" || rv.HeadSHA != head) {
			d.State, d.Stale = "pending", true
		} else if rv.DecidedAt != nil {
			s := rv.DecidedAt.Format("2006-01-02T15:04:05Z")
			d.DecidedAt = &s
		}
		out = append(out, d)
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type requestReviewerReq struct {
	Username string `json:"username"`
}

func (h *Handler) RequestReviewer(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	var req requestReviewerReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	rev, err := h.Store.GetUserByUsername(r.Context(), req.Username)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "user not found")
		return
	}
	if err := h.Store.RequestReviewer(r.Context(), pr.ID, rev.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Store.Notify(r.Context(), rev.ID, &repo.ID, "review_requested",
		"Review requested on PR #"+strconv.Itoa(pr.Number)+": "+pr.Title,
		"/"+repo.OwnerUsername+"/"+repo.Name+"/prs/"+strconv.Itoa(pr.Number))
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) RemoveReviewer(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	uid, err := strconv.ParseInt(chi.URLParam(r, "user_id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid user_id")
		return
	}
	lock := h.lockReviewWrite(w, r, repo.ID)
	if lock == nil {
		return
	}
	defer lock.Close()
	if err := h.Store.RemoveReviewer(r.Context(), pr.ID, uid); err != nil {
		httpx.WriteError(w, http.StatusNotFound, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

type reviewActionReq struct {
	Action  string `json:"action"` // "approve" | "request_changes"
	HeadSHA string `json:"head_sha"`
}

func (h *Handler) ReviewerAction(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	var req reviewActionReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	var state string
	switch req.Action {
	case "approve":
		state = "approved"
	case "request_changes":
		state = "changes_requested"
	default:
		httpx.WriteError(w, http.StatusBadRequest, "action must be approve or request_changes")
		return
	}
	lock := h.lockReviewWrite(w, r, repo.ID)
	if lock == nil {
		return
	}
	defer lock.Close()
	head, ok := h.reviewedHead(w, r, repo, pr, req.HeadSHA, true)
	if !ok {
		return
	}
	if err := h.Store.SetReviewerStateAtHead(r.Context(), pr.ID, u.ID, state, head); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	if state == "approved" {
		go h.tryFireAutoMerge(repo, pr)
	}
	w.WriteHeader(http.StatusNoContent)
}
