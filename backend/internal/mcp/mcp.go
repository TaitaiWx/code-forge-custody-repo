// Package mcp implements a minimal Model Context Protocol server over HTTP.
// MCP is the open spec used by Claude / Cursor / others to expose tools to LLM
// agents. We support a small set of repo-aware tools so an agent can navigate
// any forged repo it has read access to.
//
// Spec: https://modelcontextprotocol.io  (we implement the JSON-RPC 2.0 transport
// over POST /api/mcp/v1; SSE streaming variant is out of scope for v1).
//
// Tools exposed:
//
//	list_repos                          → all repos the caller can read
//	list_files {owner, name, ref?}      → tree at ref/HEAD
//	read_file {owner, name, ref, path}  → file content
//	search_code {query}                 → FTS5 hits
//	list_prs {owner, name, state?}      → open PRs
//	list_issues {owner, name, state?}   → open issues
package mcp

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
)

type Server struct {
	st  *store.Store
	git *gitsvc.Service
}

func New(st *store.Store, git *gitsvc.Service) *Server {
	return &Server{st: st, git: git}
}

// JSON-RPC 2.0 types
type rpcRequest struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      any             `json:"id"`
	Method  string          `json:"method"`
	Params  json.RawMessage `json:"params"`
}

type rpcResponse struct {
	JSONRPC string    `json:"jsonrpc"`
	ID      any       `json:"id"`
	Result  any       `json:"result,omitempty"`
	Error   *rpcError `json:"error,omitempty"`
}

type rpcError struct {
	Code    int    `json:"code"`
	Message string `json:"message"`
}

// MCP-specific tool descriptor.
type Tool struct {
	Name        string         `json:"name"`
	Description string         `json:"description"`
	InputSchema map[string]any `json:"inputSchema"`
}

func tools() []Tool {
	return []Tool{
		{
			Name:        "list_repos",
			Description: "List repositories visible to the caller.",
			InputSchema: map[string]any{"type": "object", "properties": map[string]any{}},
		},
		{
			Name:        "list_files",
			Description: "List files at a path within a repo (default: root, default branch).",
			InputSchema: map[string]any{
				"type":     "object",
				"required": []string{"owner", "name"},
				"properties": map[string]any{
					"owner": map[string]any{"type": "string"},
					"name":  map[string]any{"type": "string"},
					"ref":   map[string]any{"type": "string"},
					"path":  map[string]any{"type": "string"},
				},
			},
		},
		{
			Name:        "read_file",
			Description: "Read a file's contents.",
			InputSchema: map[string]any{
				"type":     "object",
				"required": []string{"owner", "name", "path"},
				"properties": map[string]any{
					"owner": map[string]any{"type": "string"},
					"name":  map[string]any{"type": "string"},
					"ref":   map[string]any{"type": "string"},
					"path":  map[string]any{"type": "string"},
				},
			},
		},
		{
			Name:        "search_code",
			Description: "Full-text search over indexed default-branch files (FTS5).",
			InputSchema: map[string]any{
				"type":     "object",
				"required": []string{"query"},
				"properties": map[string]any{
					"query": map[string]any{"type": "string"},
				},
			},
		},
		{
			Name:        "list_prs",
			Description: "List pull requests for a repo (default state: open).",
			InputSchema: map[string]any{
				"type":     "object",
				"required": []string{"owner", "name"},
				"properties": map[string]any{
					"owner": map[string]any{"type": "string"},
					"name":  map[string]any{"type": "string"},
					"state": map[string]any{"type": "string", "enum": []string{"open", "closed", "merged", "all"}},
				},
			},
		},
		{
			Name:        "list_issues",
			Description: "List issues for a repo (default state: open).",
			InputSchema: map[string]any{
				"type":     "object",
				"required": []string{"owner", "name"},
				"properties": map[string]any{
					"owner": map[string]any{"type": "string"},
					"name":  map[string]any{"type": "string"},
					"state": map[string]any{"type": "string", "enum": []string{"open", "closed", "all"}},
				},
			},
		},
		{
			Name:        "create_issue",
			Description: "Open a new issue on a repo.",
			InputSchema: map[string]any{
				"type":     "object",
				"required": []string{"owner", "name", "title"},
				"properties": map[string]any{
					"owner":       map[string]any{"type": "string"},
					"name":        map[string]any{"type": "string"},
					"title":       map[string]any{"type": "string"},
					"description": map[string]any{"type": "string"},
				},
			},
		},
		{
			Name:        "comment_issue",
			Description: "Add a comment to an existing issue.",
			InputSchema: map[string]any{
				"type":     "object",
				"required": []string{"owner", "name", "number", "body"},
				"properties": map[string]any{
					"owner":  map[string]any{"type": "string"},
					"name":   map[string]any{"type": "string"},
					"number": map[string]any{"type": "integer"},
					"body":   map[string]any{"type": "string"},
				},
			},
		},
		{
			Name:        "open_pr",
			Description: "Open a pull request from source_branch into target_branch.",
			InputSchema: map[string]any{
				"type":     "object",
				"required": []string{"owner", "name", "title", "source_branch", "target_branch"},
				"properties": map[string]any{
					"owner":         map[string]any{"type": "string"},
					"name":          map[string]any{"type": "string"},
					"title":         map[string]any{"type": "string"},
					"description":   map[string]any{"type": "string"},
					"source_branch": map[string]any{"type": "string"},
					"target_branch": map[string]any{"type": "string"},
				},
			},
		},
		{
			Name:        "comment_pr",
			Description: "Add a comment to a pull request.",
			InputSchema: map[string]any{
				"type":     "object",
				"required": []string{"owner", "name", "number", "body"},
				"properties": map[string]any{
					"owner":  map[string]any{"type": "string"},
					"name":   map[string]any{"type": "string"},
					"number": map[string]any{"type": "integer"},
					"body":   map[string]any{"type": "string"},
				},
			},
		},
	}
}

// Handle dispatches a single JSON-RPC request. The user is the authenticated
// forged user (or nil for anonymous).
func (s *Server) Handle(ctx context.Context, viewer *store.User, body []byte) ([]byte, error) {
	var req rpcRequest
	if err := json.Unmarshal(body, &req); err != nil {
		return jsonRPCError(nil, -32700, "parse error: "+err.Error())
	}
	if req.JSONRPC != "2.0" {
		return jsonRPCError(req.ID, -32600, "invalid request: jsonrpc must be 2.0")
	}
	// Notifications (e.g. "notifications/initialized", sent by every MCP
	// client right after the handshake) must not be answered. Returning an
	// error object here made strict clients abort the session.
	if strings.HasPrefix(req.Method, "notifications/") {
		return nil, nil
	}
	switch req.Method {
	case "ping":
		return jsonRPCResult(req.ID, map[string]any{})
	case "initialize":
		return jsonRPCResult(req.ID, map[string]any{
			"protocolVersion": "2024-11-05",
			"capabilities":    map[string]any{"tools": map[string]any{}},
			"serverInfo":      map[string]any{"name": "forged", "version": "1.0.0"},
		})
	case "tools/list":
		return jsonRPCResult(req.ID, map[string]any{"tools": tools()})
	case "tools/call":
		var p struct {
			Name      string          `json:"name"`
			Arguments json.RawMessage `json:"arguments"`
		}
		if err := json.Unmarshal(req.Params, &p); err != nil {
			return jsonRPCError(req.ID, -32602, "invalid params: "+err.Error())
		}
		out, err := s.callTool(ctx, viewer, p.Name, p.Arguments)
		if err != nil {
			var ip *invalidParamsError
			if errors.As(err, &ip) {
				return jsonRPCError(req.ID, -32602, "invalid params: "+ip.msg)
			}
			return jsonRPCError(req.ID, -32000, err.Error())
		}
		return jsonRPCResult(req.ID, map[string]any{
			"content": []map[string]any{{"type": "text", "text": out}},
		})
	default:
		return jsonRPCError(req.ID, -32601, "method not found: "+req.Method)
	}
}

func (s *Server) callTool(ctx context.Context, viewer *store.User, name string, args json.RawMessage) (string, error) {
	uid := int64(0)
	isAdmin := false
	if viewer != nil {
		uid = viewer.ID
		isAdmin = viewer.IsAdmin
	}
	switch name {
	case "list_repos":
		repos, err := s.st.ListAccessibleReposActive(ctx, uid, isAdmin)
		if err != nil {
			return "", err
		}
		var b strings.Builder
		for _, r := range repos {
			fmt.Fprintf(&b, "%s/%s — %s\n", r.OwnerUsername, r.Name, r.Description)
		}
		return b.String(), nil

	case "list_files":
		var p struct{ Owner, Name, Ref, Path string }
		if err := json.Unmarshal(args, &p); err != nil {
			return "", invalidParams("arguments: " + err.Error())
		}
		repo, err := s.checkRead(ctx, p.Owner, p.Name, uid, isAdmin)
		if err != nil {
			return "", err
		}
		ref := p.Ref
		if ref == "" {
			ref = repo.DefaultBranch
		}
		entries, err := s.git.Tree(repo.OwnerUsername, repo.Name, ref, p.Path)
		if err != nil {
			return "", err
		}
		var b strings.Builder
		for _, e := range entries {
			marker := "f"
			if e.Type == "tree" {
				marker = "d"
			}
			fmt.Fprintf(&b, "%s  %s\n", marker, e.Name)
		}
		return b.String(), nil

	case "read_file":
		var p struct{ Owner, Name, Ref, Path string }
		if err := json.Unmarshal(args, &p); err != nil {
			return "", invalidParams("arguments: " + err.Error())
		}
		repo, err := s.checkRead(ctx, p.Owner, p.Name, uid, isAdmin)
		if err != nil {
			return "", err
		}
		ref := p.Ref
		if ref == "" {
			ref = repo.DefaultBranch
		}
		data, err := s.git.Blob(repo.OwnerUsername, repo.Name, ref, p.Path)
		if err != nil {
			return "", err
		}
		// Cap at 64 KB to avoid blowing context.
		if len(data) > 64*1024 {
			return string(data[:64*1024]) + "\n\n[... truncated, use a smaller chunk ...]", nil
		}
		return string(data), nil

	case "search_code":
		var p struct{ Query string }
		if err := json.Unmarshal(args, &p); err != nil {
			return "", invalidParams("arguments: " + err.Error())
		}
		hits, err := s.st.SearchFiles(ctx, p.Query, uid, isAdmin, 30)
		if err != nil {
			return "", err
		}
		var b strings.Builder
		for _, h := range hits {
			fmt.Fprintf(&b, "%s/%s @ %s — %s\n  %s\n",
				h.Owner, h.Repo, h.Path, h.Ref, strings.ReplaceAll(h.Snippet, "\n", " "))
		}
		if b.Len() == 0 {
			return "(no matches)", nil
		}
		return b.String(), nil

	case "list_prs":
		var p struct{ Owner, Name, State string }
		if err := json.Unmarshal(args, &p); err != nil {
			return "", invalidParams("arguments: " + err.Error())
		}
		repo, err := s.checkRead(ctx, p.Owner, p.Name, uid, isAdmin)
		if err != nil {
			return "", err
		}
		state := p.State
		if state == "" {
			state = "open"
		}
		prs, err := s.st.ListPRs(ctx, repo.ID, state)
		if err != nil {
			return "", err
		}
		var b strings.Builder
		for _, pr := range prs {
			fmt.Fprintf(&b, "#%d [%s] %s — %s → %s by %s\n",
				pr.Number, pr.State, pr.Title, pr.SourceBranch, pr.TargetBranch, pr.AuthorName)
		}
		if b.Len() == 0 {
			return "(none)", nil
		}
		return b.String(), nil

	case "list_issues":
		var p struct{ Owner, Name, State string }
		if err := json.Unmarshal(args, &p); err != nil {
			return "", invalidParams("arguments: " + err.Error())
		}
		repo, err := s.checkRead(ctx, p.Owner, p.Name, uid, isAdmin)
		if err != nil {
			return "", err
		}
		state := p.State
		if state == "" {
			state = "open"
		}
		issues, err := s.st.ListIssues(ctx, repo.ID, state)
		if err != nil {
			return "", err
		}
		var b strings.Builder
		for _, i := range issues {
			fmt.Fprintf(&b, "#%d [%s] %s — by %s\n", i.Number, i.State, i.Title, i.AuthorName)
		}
		if b.Len() == 0 {
			return "(none)", nil
		}
		return b.String(), nil

	// --- write tools (require auth) ---
	case "create_issue":
		if viewer == nil {
			return "", errors.New("authentication required for write tools")
		}
		var p struct{ Owner, Name, Title, Description string }
		if err := json.Unmarshal(args, &p); err != nil {
			return "", invalidParams("arguments: " + err.Error())
		}
		repo, err := s.checkRead(ctx, p.Owner, p.Name, uid, isAdmin)
		if err != nil {
			return "", err
		}
		issue, err := s.st.CreateIssue(ctx, repo.ID, viewer.ID, p.Title, p.Description)
		if err != nil {
			return "", err
		}
		return fmt.Sprintf("Opened #%d: %s", issue.Number, issue.Title), nil

	case "comment_issue":
		if viewer == nil {
			return "", errors.New("authentication required for write tools")
		}
		var p struct {
			Owner, Name string
			Number      int
			Body        string
		}
		if err := json.Unmarshal(args, &p); err != nil {
			return "", invalidParams("arguments: " + err.Error())
		}
		repo, err := s.checkRead(ctx, p.Owner, p.Name, uid, isAdmin)
		if err != nil {
			return "", err
		}
		issue, err := s.st.GetIssue(ctx, repo.ID, p.Number)
		if err != nil {
			return "", errors.New("issue not found")
		}
		c, err := s.st.AddIssueComment(ctx, issue.ID, viewer.ID, p.Body)
		if err != nil {
			return "", err
		}
		return fmt.Sprintf("Comment posted on issue #%d (id=%d)", issue.Number, c.ID), nil

	case "open_pr":
		if viewer == nil {
			return "", errors.New("authentication required for write tools")
		}
		// Explicit tags: encoding/json's case-insensitive matching does not
		// map "source_branch" onto SourceBranch, so without them every
		// open_pr call failed with "source and target branches required".
		var p struct {
			Owner        string `json:"owner"`
			Name         string `json:"name"`
			Title        string `json:"title"`
			Description  string `json:"description"`
			SourceBranch string `json:"source_branch"`
			TargetBranch string `json:"target_branch"`
		}
		if err := json.Unmarshal(args, &p); err != nil {
			return "", invalidParams("arguments: " + err.Error())
		}
		repo, err := s.checkRead(ctx, p.Owner, p.Name, uid, isAdmin)
		if err != nil {
			return "", err
		}
		// Same guard as the REST handler: both branches must exist, otherwise
		// the agent leaves a dangling PR that can never be merged.
		if _, err := s.git.Compare(repo.OwnerUsername, repo.Name, p.TargetBranch, p.SourceBranch); err != nil {
			return "", fmt.Errorf("branch error: %w", err)
		}
		pr, err := s.st.CreatePR(ctx, repo.ID, viewer.ID, p.Title, p.Description, p.SourceBranch, p.TargetBranch)
		if err != nil {
			return "", err
		}
		return fmt.Sprintf("Opened PR #%d: %s (%s → %s)", pr.Number, pr.Title, pr.SourceBranch, pr.TargetBranch), nil

	case "comment_pr":
		if viewer == nil {
			return "", errors.New("authentication required for write tools")
		}
		var p struct {
			Owner, Name string
			Number      int
			Body        string
		}
		if err := json.Unmarshal(args, &p); err != nil {
			return "", invalidParams("arguments: " + err.Error())
		}
		repo, err := s.checkRead(ctx, p.Owner, p.Name, uid, isAdmin)
		if err != nil {
			return "", err
		}
		pr, err := s.st.GetPR(ctx, repo.ID, p.Number)
		if err != nil {
			return "", errors.New("PR not found")
		}
		c, err := s.st.AddPRComment(ctx, pr.ID, viewer.ID, p.Body)
		if err != nil {
			return "", err
		}
		return fmt.Sprintf("Comment posted on PR #%d (id=%d)", pr.Number, c.ID), nil
	}
	return "", invalidParams("unknown tool: " + name)
}

func (s *Server) checkRead(ctx context.Context, owner, name string, uid int64, isAdmin bool) (*store.Repo, error) {
	repo, err := s.st.GetRepo(ctx, owner, name)
	// Soft-deleted repos are 404 everywhere else (see http loadRepo); don't
	// let an agent keep reading or writing to something sitting in the trash.
	if err != nil || s.st.IsRepoDeleted(ctx, repo.ID) {
		return nil, errors.New("repo not found")
	}
	if !s.st.CanRead(ctx, repo, uid, isAdmin) {
		return nil, errors.New("forbidden")
	}
	return repo, nil
}

// invalidParamsError marks failures caused by the caller's arguments so
// Handle can map them to JSON-RPC -32602 instead of a generic -32000.
type invalidParamsError struct{ msg string }

func (e *invalidParamsError) Error() string { return e.msg }

func invalidParams(msg string) error { return &invalidParamsError{msg: msg} }

func jsonRPCResult(id any, result any) ([]byte, error) {
	return json.Marshal(rpcResponse{JSONRPC: "2.0", ID: id, Result: result})
}

func jsonRPCError(id any, code int, msg string) ([]byte, error) {
	return json.Marshal(rpcResponse{JSONRPC: "2.0", ID: id, Error: &rpcError{Code: code, Message: msg}})
}
