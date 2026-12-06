package pull

import (
	"encoding/json"
	"net/http"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// --- PR drafts: toggle and create ---

type prDraftReq struct {
	Draft bool `json:"draft"`
}

func (h *Handler) PRSetDraft(w http.ResponseWriter, r *http.Request) {
	pr, repo, ok := h.LoadPR(w, r)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if u.ID != pr.AuthorID && !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "only the author or a maintainer can change draft state")
		return
	}
	var req prDraftReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	lock := h.lockMergeQueue(w, repo.ID)
	if lock == nil {
		return
	}
	defer lock.Close()
	if err := h.Store.SetPRDraft(r.Context(), pr.ID, req.Draft); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out, _ := h.Store.GetPRByID(r.Context(), pr.ID)
	httpx.WriteJSON(w, http.StatusOK, toPRDTO(out))
}
