package explore

import (
	"io"
	"net/http"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// --- MCP server endpoint ---

func (h *Handler) HandleMCP(w http.ResponseWriter, r *http.Request) {
	if h.MCP == nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "mcp not initialized")
		return
	}
	body, err := io.ReadAll(r.Body)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "read body: "+err.Error())
		return
	}
	resp, err := h.MCP.Handle(r.Context(), auth.FromContext(r.Context()), body)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if resp == nil {
		// JSON-RPC notification: no response body (MCP Streamable HTTP → 202).
		w.WriteHeader(http.StatusAccepted)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	w.Write(resp)
}
