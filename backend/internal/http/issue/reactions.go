package issue

import (
	"encoding/json"
	"net/http"
	"strconv"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- Reactions ---

type reactionReq struct {
	Emoji string `json:"emoji"`
}

func (h *Handler) ReactionRoute(targetKind string) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		u := auth.FromContext(r.Context())
		id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
		if err != nil {
			httpx.WriteError(w, http.StatusBadRequest, "invalid id")
			return
		}
		switch r.Method {
		case http.MethodGet:
			summaries, err := h.Store.ListReactions(r.Context(), targetKind, id, u.ID)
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
			if _, err := h.Store.AddReaction(r.Context(), targetKind, id, u.ID, req.Emoji); err != nil {
				httpx.WriteError(w, http.StatusBadRequest, err.Error())
				return
			}
			summaries, _ := h.Store.ListReactions(r.Context(), targetKind, id, u.ID)
			httpx.WriteJSON(w, http.StatusOK, summaries)
		case http.MethodDelete:
			emoji := r.URL.Query().Get("emoji")
			if err := h.Store.RemoveReaction(r.Context(), targetKind, id, u.ID, emoji); err != nil {
				httpx.WriteError(w, http.StatusInternalServerError, err.Error())
				return
			}
			summaries, _ := h.Store.ListReactions(r.Context(), targetKind, id, u.ID)
			httpx.WriteJSON(w, http.StatusOK, summaries)
		default:
			w.Header().Set("Allow", "GET, POST, DELETE")
			httpx.WriteError(w, http.StatusMethodNotAllowed, "method not allowed")
		}
	}
}

// BodyReactionRoute serves reactions on a PR / Issue body (not on its comments).
// `kind` is "pr" or "issue".
func (h *Handler) BodyReactionRoute(kind string) http.HandlerFunc {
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
