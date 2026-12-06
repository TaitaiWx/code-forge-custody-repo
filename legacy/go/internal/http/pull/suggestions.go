package pull

import (
	"net/http"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// PR review "suggested change" blocks.
//
// A reviewer writes a comment like:
//
//   This loop should use range:
//
//   ```suggestion
//   for i, v := range items {
//       fmt.Println(i, v)
//   }
//   ```
//
// On the PR's Files tab, that comment renders with a one-click "Apply
// suggestion" button. The author commits the replacement directly to the PR
// branch.
//
// We parse the suggestion block on apply (not on save) so the comment body
// stays the original markdown — easy to inspect via /api/.../reviews.

// ParseSuggestion finds the FIRST ```suggestion …``` fenced block in body.
// Returns (suggestion text, true) or ("", false).
func ParseSuggestion(body string) (string, bool) {
	const fence = "```suggestion"
	i := strings.Index(body, fence)
	if i < 0 {
		return "", false
	}
	rest := body[i+len(fence):]
	// Skip optional newline after the fence.
	rest = strings.TrimPrefix(rest, "\n")
	end := strings.Index(rest, "```")
	if end < 0 {
		return "", false
	}
	return strings.TrimSuffix(rest[:end], "\n"), true
}

// POST /api/repos/{owner}/{name}/prs/{number}/reviews/{id}/apply
//
// Applies the `suggestion` block from the named review comment as a new commit
// on the PR's source branch. Caller must have write on the source repo (which
// for cross-fork PRs is the FORK, not the upstream — open question for v1, see
// note inside).
func (h *Handler) ApplySuggestion(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	num, err := strconv.Atoi(chi.URLParam(r, "number"))
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "bad number")
		return
	}
	commentID, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "bad comment id")
		return
	}
	pr, err := h.Store.GetPR(r.Context(), repo.ID, num)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "PR not found")
		return
	}
	comments, err := h.Store.ListReviewComments(r.Context(), pr.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	var c *struct {
		ID     int64
		File   string
		Line   int
		Body   string
		Author string
	}
	for _, rc := range comments {
		if rc.ID == commentID {
			c = &struct {
				ID     int64
				File   string
				Line   int
				Body   string
				Author string
			}{rc.ID, rc.File, rc.Line, rc.Body, rc.AuthorName}
			break
		}
	}
	if c == nil {
		httpx.WriteError(w, http.StatusNotFound, "review comment not found on this PR")
		return
	}
	suggestion, ok := ParseSuggestion(c.Body)
	if !ok {
		httpx.WriteError(w, http.StatusBadRequest, "comment has no ```suggestion block")
		return
	}
	if c.File == "" || c.Line <= 0 {
		httpx.WriteError(w, http.StatusBadRequest, "review comment lacks file/line context")
		return
	}

	// A fork suggestion belongs on the source branch, not on its review snapshot.
	if strings.HasPrefix(pr.SourceBranch, "refs/forks/") {
		httpx.WriteError(w, http.StatusBadRequest,
			"apply-suggestion not supported for cross-fork PRs yet — apply locally and push")
		return
	}
	if !h.AllowBranchWrite(w, r, repo, pr.SourceBranch) {
		return
	}

	// Read the current file content at the source-branch tip.
	current, err := h.Git.Blob(repo.OwnerUsername, repo.Name, pr.SourceBranch, c.File)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "read file at source branch: "+err.Error())
		return
	}
	lines := strings.Split(string(current), "\n")
	if c.Line < 1 || c.Line > len(lines) {
		httpx.WriteError(w, http.StatusBadRequest, "comment line is out of range for current file")
		return
	}
	// Replace the single line. (GitHub also supports multi-line ranges via
	// `start_line` on the comment; we don't track that yet — replace the one
	// commented line.)
	idx := c.Line - 1
	suggestionLines := strings.Split(suggestion, "\n")
	newLines := make([]string, 0, len(lines)+len(suggestionLines))
	newLines = append(newLines, lines[:idx]...)
	newLines = append(newLines, suggestionLines...)
	newLines = append(newLines, lines[idx+1:]...)
	newContent := strings.Join(newLines, "\n")

	u := auth.FromContext(r.Context())
	msg := "Apply suggestion from " + c.Author + " (PR #" + strconv.Itoa(num) + ")\n\n" +
		"Co-authored-by: " + c.Author + " <" + c.Author + "@users.noreply." + repo.OwnerUsername + ">"
	if err := h.CheckWebSecretContent(r.Context(), repo.ID, u.Username, newContent, msg); err != nil {
		httpx.WriteSecretProtectionError(w, err)
		return
	}
	publish, _ := h.RepoPublisher(r.Context(), repo.ID, u.Username, nil)
	sha, err := h.Git.FileEdit(repo.OwnerUsername, repo.Name, pr.SourceBranch, c.File, newContent, u.Username, u.Email, msg, publish)
	if err != nil {
		if !httpx.WriteSecretProtectionError(w, err) {
			httpx.WriteError(w, http.StatusInternalServerError, "commit suggestion: "+err.Error())
		}
		return
	}
	h.Audit(r, "pr.suggestion.apply", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"pr": num, "comment_id": commentID, "file": c.File, "line": c.Line, "sha": sha})
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"applied":    true,
		"commit_sha": sha,
		"file":       c.File,
		"line":       c.Line,
	})
}
