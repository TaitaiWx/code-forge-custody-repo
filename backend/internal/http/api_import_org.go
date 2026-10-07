package http

import (
	"context"
	"encoding/json"
	"net/http"
	"strings"
	"sync"
	"time"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/importer"
	"github.com/fengwenxuan/forged/internal/store"
)

// Bulk import from a GitHub org/user. Wraps the existing single-repo import
// flow (handleImportStart / runImport) with an enumeration pass + a bounded
// worker pool so a 50-repo org doesn't blow up either the GH rate limit or
// the local disk.
//
//   POST /api/import-from-github
//   body: {
//     org:              "novel-isr",           # required: GH org name OR username
//     token:            "ghp_***",             # optional: GH PAT for private repos / higher rate limit
//     target_namespace: "novel-isr",           # optional: forged owner under which to land repos (defaults to caller's username)
//     include_private:  false,                 # default false
//     include_forks:    false,                 # default false
//     include_archived: false,                 # default false
//     name_prefix:      "isr-",                # optional: only import repos matching this prefix
//     dry_run:          false                  # if true, return the would-import list without doing it
//   }
//
// Response:
//   200 {discovered: N, queued: M, skipped: [...], imports: [{name, import_id, source_url}, ...]}
//
// The actual git clones happen in background goroutines after the response
// returns. Caller polls each import_id via the existing
//   GET /api/imports/:id
// endpoint for individual status, or
//   GET /api/imports
// for everything they've ever kicked off.

type importOrgReq struct {
	Org             string `json:"org"`
	Token           string `json:"token"`
	TargetNamespace string `json:"target_namespace"`
	IncludePrivate  bool   `json:"include_private"`
	IncludeForks    bool   `json:"include_forks"`
	IncludeArchived bool   `json:"include_archived"`
	NamePrefix      string `json:"name_prefix"`
	DryRun          bool   `json:"dry_run"`
}

type importOrgItem struct {
	Name      string `json:"name"`
	SourceURL string `json:"source_url"`
	ImportID  int64  `json:"import_id,omitempty"`
	Status    string `json:"status"` // "queued" | "skipped" | "exists"
	Reason    string `json:"reason,omitempty"`
}

// Maximum concurrent imports per bulk request. Keep low so a 50-repo org
// doesn't try to clone 50 things in parallel and saturate the network /
// hit GH's clone rate limits. 4 is a safe default; could be made configurable.
const maxConcurrentBulkImports = 4

func (h *Handler) handleImportFromGitHub(w http.ResponseWriter, r *http.Request) {
	caller := auth.FromContext(r.Context())
	if caller == nil {
		writeError(w, http.StatusUnauthorized, "auth required")
		return
	}

	var req importOrgReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	req.Org = strings.TrimSpace(req.Org)
	if req.Org == "" {
		writeError(w, http.StatusBadRequest, "org required")
		return
	}
	if req.TargetNamespace == "" {
		req.TargetNamespace = caller.Username
	}
	// If the caller asks to land repos under a name other than their own,
	// they must be admin OR an owner of that org in forged. The simpler
	// rule for v1: admin-only for non-self targets. This avoids needing to
	// thread NamespaceLookup permission checks here.
	if req.TargetNamespace != caller.Username && !caller.IsAdmin {
		writeError(w, http.StatusForbidden, "non-self target_namespace requires admin")
		return
	}

	// 1 — enumerate.
	listCtx, cancel := context.WithTimeout(r.Context(), 60*time.Second)
	defer cancel()
	gh := importer.NewGHLister()
	repos, err := gh.ListOrgRepos(listCtx, req.Org, req.Token)
	if err != nil {
		writeError(w, http.StatusBadGateway, "github enumerate: "+err.Error())
		return
	}

	// 2 — filter.
	items := make([]importOrgItem, 0, len(repos))
	for _, repo := range repos {
		if repo.Private && !req.IncludePrivate {
			items = append(items, importOrgItem{Name: repo.Name, SourceURL: repo.CloneURL, Status: "skipped", Reason: "private"})
			continue
		}
		if repo.Fork && !req.IncludeForks {
			items = append(items, importOrgItem{Name: repo.Name, SourceURL: repo.CloneURL, Status: "skipped", Reason: "fork"})
			continue
		}
		if repo.Archived && !req.IncludeArchived {
			items = append(items, importOrgItem{Name: repo.Name, SourceURL: repo.CloneURL, Status: "skipped", Reason: "archived"})
			continue
		}
		if req.NamePrefix != "" && !strings.HasPrefix(repo.Name, req.NamePrefix) {
			items = append(items, importOrgItem{Name: repo.Name, SourceURL: repo.CloneURL, Status: "skipped", Reason: "name-prefix-mismatch"})
			continue
		}
		// Already imported under target_namespace? Mark as exists (idempotent
		// for re-runs of the bulk command).
		if _, err := h.store.GetRepo(r.Context(), req.TargetNamespace, repo.Name); err == nil {
			items = append(items, importOrgItem{Name: repo.Name, SourceURL: repo.CloneURL, Status: "exists"})
			continue
		}
		items = append(items, importOrgItem{Name: repo.Name, SourceURL: repo.CloneURL, Status: "queued"})
	}

	if req.DryRun {
		writeJSON(w, http.StatusOK, map[string]any{
			"discovered": len(repos),
			"queued":     countByStatus(items, "queued"),
			"items":      items,
		})
		return
	}

	// 3 — create import rows + dispatch background workers.
	owner := caller
	if req.TargetNamespace != caller.Username {
		// Caller already passed the admin gate above. Resolve the target user
		// so the per-import row points at the right user_id.
		u, err := h.store.GetUserByUsername(r.Context(), req.TargetNamespace)
		if err == nil && u != nil {
			owner = u
		}
	}
	queued := 0
	var dispatch []importOrgItem
	for i := range items {
		if items[i].Status != "queued" {
			continue
		}
		id, err := h.store.CreateImport(r.Context(), owner.ID, items[i].SourceURL)
		if err != nil {
			items[i].Status = "skipped"
			items[i].Reason = "create-import-row: " + err.Error()
			continue
		}
		items[i].ImportID = id
		queued++
		dispatch = append(dispatch, items[i])
	}

	// Bounded fan-out. The existing single-repo runImport handles its own
	// timeout + cleanup. We just gate concurrency here.
	go func(items []importOrgItem) {
		sem := make(chan struct{}, maxConcurrentBulkImports)
		var wg sync.WaitGroup
		for _, it := range items {
			sem <- struct{}{}
			wg.Add(1)
			go func(it importOrgItem) {
				defer wg.Done()
				defer func() { <-sem }()
				h.runImport(it.ImportID, owner, it.SourceURL, it.Name, req.Token)
			}(it)
		}
		wg.Wait()
	}(dispatch)

	writeJSON(w, http.StatusAccepted, map[string]any{
		"discovered":  len(repos),
		"queued":      queued,
		"items":       items,
		"note":        "imports run in background; poll /api/imports/<id> for individual status",
	})
}

func countByStatus(items []importOrgItem, status string) int {
	n := 0
	for _, i := range items {
		if i.Status == status {
			n++
		}
	}
	return n
}

// Compile-time guarantee that the importer package types we reference still
// match — caught when the importer's GHRepo shape changes incompatibly.
var _ = importer.GHRepo{}
var _ = store.User{}
