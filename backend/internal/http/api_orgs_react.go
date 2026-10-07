package http

import (
	"encoding/json"
	"net/http"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// bodyReactionRoute serves reactions on a PR / Issue body (not on its comments).
// `kind` is "pr" or "issue".
func (h *Handler) bodyReactionRoute(kind string) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		u := auth.FromContext(r.Context())
		var targetID int64
		var targetKind string
		switch kind {
		case "pr":
			pr, _, ok := h.LoadPR(w, r)
			if !ok {
				return
			}
			targetID = pr.ID
			targetKind = store.ReactionPRBody
		case "issue":
			issue, _, ok := h.LoadIssue(w, r)
			if !ok {
				return
			}
			targetID = issue.ID
			targetKind = store.ReactionIssueBody
		default:
			httpx.WriteError(w, http.StatusBadRequest, "unknown reaction target")
			return
		}
		switch r.Method {
		case http.MethodGet:
			summaries, err := h.Store.ListReactions(r.Context(), targetKind, targetID, u.ID)
			if err != nil {
				httpx.WriteError(w, http.StatusInternalServerError, err.Error())
				return
			}
			httpx.WriteJSON(w, http.StatusOK, summaries)
		case http.MethodPost:
			var req reactionReq
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				httpx.WriteError(w, http.StatusBadRequest, "invalid json")
				return
			}
			if _, err := h.Store.AddReaction(r.Context(), targetKind, targetID, u.ID, req.Emoji); err != nil {
				httpx.WriteError(w, http.StatusBadRequest, err.Error())
				return
			}
			summaries, _ := h.Store.ListReactions(r.Context(), targetKind, targetID, u.ID)
			httpx.WriteJSON(w, http.StatusOK, summaries)
		case http.MethodDelete:
			emoji := r.URL.Query().Get("emoji")
			if err := h.Store.RemoveReaction(r.Context(), targetKind, targetID, u.ID, emoji); err != nil {
				httpx.WriteError(w, http.StatusInternalServerError, err.Error())
				return
			}
			summaries, _ := h.Store.ListReactions(r.Context(), targetKind, targetID, u.ID)
			httpx.WriteJSON(w, http.StatusOK, summaries)
		}
	}
}
