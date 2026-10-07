package repo

import (
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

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
func (h *Handler) ListIssueTemplates(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	out := h.scanIssueTemplates(repo)
	httpx.WriteJSON(w, http.StatusOK, out)
}

// /api/repos/{owner}/{name}/templates/pr — return the single PR template if any.
func (h *Handler) GetPRTemplate(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	for _, p := range []string{
		".github/PULL_REQUEST_TEMPLATE.md",
		".github/pull_request_template.md",
		"PULL_REQUEST_TEMPLATE.md",
		"docs/PULL_REQUEST_TEMPLATE.md",
	} {
		if body, found := h.Git.FindFile(repo.OwnerUsername, repo.Name, repo.DefaultBranch, p); found {
			httpx.WriteJSON(w, http.StatusOK, templateInfo{Name: "default", Body: string(body), Filename: p})
			return
		}
	}
	httpx.WriteJSON(w, http.StatusOK, nil)
}

func (h *Handler) scanIssueTemplates(repo *store.Repo) []templateInfo {
	out := []templateInfo{}
	// Single-file templates first.
	for _, p := range []string{
		".github/ISSUE_TEMPLATE.md",
		".github/issue_template.md",
		"ISSUE_TEMPLATE.md",
	} {
		if body, found := h.Git.FindFile(repo.OwnerUsername, repo.Name, repo.DefaultBranch, p); found {
			out = append(out, templateInfo{Name: "default", Body: string(body), Filename: p})
		}
	}
	// Directory of templates: .github/ISSUE_TEMPLATE/*.md
	for _, dir := range []string{".github/ISSUE_TEMPLATE", ".github/issue_template"} {
		for _, name := range h.Git.ListDir(repo.OwnerUsername, repo.Name, repo.DefaultBranch, dir) {
			lower := strings.ToLower(name)
			if !strings.HasSuffix(lower, ".md") && !strings.HasSuffix(lower, ".markdown") {
				continue
			}
			body, found := h.Git.FindFile(repo.OwnerUsername, repo.Name, repo.DefaultBranch, dir+"/"+name)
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
