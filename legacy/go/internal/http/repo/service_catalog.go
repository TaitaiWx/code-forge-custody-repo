package repo

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"strings"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/catalog"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

const catalogPageSize = 20

type catalogEntry struct {
	Repository httpx.RepoDTO      `json:"repository"`
	Component  *catalog.Component `json:"component,omitempty"`
	Revision   string             `json:"revision,omitempty"`
	Issue      string             `json:"issue,omitempty"`
}

type repoCatalogEntry struct {
	catalogEntry
	Registered   bool               `json:"registered"`
	CanManage    bool               `json:"can_manage"`
	CanBootstrap bool               `json:"can_bootstrap"`
	Pipeline     *catalogPipeline   `json:"latest_pipeline,omitempty"`
	Deployment   *catalogDeployment `json:"latest_deployment,omitempty"`
}

type catalogPipeline struct {
	ID        int64  `json:"id"`
	Ref       string `json:"ref"`
	CommitSHA string `json:"commit_sha"`
	Status    string `json:"status"`
}

type catalogDeployment struct {
	Environment string                    `json:"environment"`
	CommitSHA   string                    `json:"commit_sha"`
	State       string                    `json:"state"`
	Observation *store.DeploymentDelivery `json:"observation,omitempty"`
}

func (h *Handler) ListServiceCatalog(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	actor := auth.FromContext(ctx)
	query := r.URL.Query()
	var after int64
	if cursor := query.Get("after"); cursor != "" {
		var err error
		after, err = strconv.ParseInt(cursor, 10, 64)
		if err != nil || after < 1 {
			httpx.WriteError(w, http.StatusBadRequest, "invalid catalog cursor")
			return
		}
	}
	repos, err := h.Store.ListServiceCatalogRepos(ctx, actor.ID, actor.IsAdmin, strings.TrimSpace(query.Get("namespace")), after, catalogPageSize+1)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not list catalog services")
		return
	}
	var next int64
	if len(repos) > catalogPageSize {
		repos = repos[:catalogPageSize]
		next = repos[len(repos)-1].ID
	}
	entries := make([]catalogEntry, 0, len(repos))
	for _, repo := range repos {
		if ctx.Err() != nil {
			return
		}
		entry, _ := h.readCatalogEntry(repo)
		entries = append(entries, entry)
	}
	httpx.WriteJSON(w, http.StatusOK, struct {
		Items []catalogEntry `json:"items"`
		Next  int64          `json:"next,omitempty"`
	}{entries, next})
}

func (h *Handler) GetRepoServiceCatalog(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	ctx := r.Context()
	actor := auth.FromContext(ctx)
	registered, err := h.Store.ServiceCatalogRegistered(ctx, repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not load catalog registration")
		return
	}
	entry, _ := h.readCatalogEntry(repo)
	out := repoCatalogEntry{
		catalogEntry: entry, Registered: registered,
		CanManage: h.Store.CanAdminRepoCtx(ctx, repo, actor.ID, actor.IsAdmin),
	}
	if out.CanManage && !repo.IsArchived && entry.Issue == "missing" && entry.Revision == "" {
		out.CanBootstrap, _ = h.Git.IsEmpty(repo.OwnerUsername, repo.Name)
	}
	if registered && !h.loadCatalogDelivery(w, r, repo.ID, &out) {
		return
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) BootstrapRepoServiceCatalog(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	ctx := r.Context()
	actor := auth.FromContext(ctx)
	if repo.IsArchived || !h.Store.CanAdminRepoCtx(ctx, repo, actor.ID, actor.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "an active repository and administrator access are required")
		return
	}
	empty, err := h.Git.IsEmpty(repo.OwnerUsername, repo.Name)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not check the repository")
		return
	}
	if !empty {
		httpx.WriteError(w, http.StatusConflict, "service template requires an empty repository")
		return
	}
	if !h.AllowBranchCreation(w, r, repo, repo.DefaultBranch) {
		return
	}
	var req struct {
		Owner string `json:"owner"`
	}
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 4096)).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid service template request")
		return
	}
	componentName := strings.Trim(strings.ToLower(repo.Name), "._-")
	if componentName == "" || len(componentName) > 63 {
		componentName = "service-" + strconv.FormatInt(repo.ID, 10)
	}
	files, err := catalog.BootstrapFiles(componentName, strings.TrimSpace(req.Owner))
	if err != nil {
		httpx.WriteError(w, http.StatusUnprocessableEntity, err.Error())
		return
	}
	if err := h.CheckWebSecretContent(ctx, repo.ID, actor.Username, req.Owner, ""); err != nil {
		httpx.WriteSecretProtectionError(w, err)
		return
	}
	publish, _ := h.RepoPublisher(ctx, repo.ID, actor.Username, nil)
	sha, err := h.Git.InitFirstCommitFiles(ctx, repo.OwnerUsername, repo.Name, repo.DefaultBranch, files, actor.Username, actor.Email, "Initialize service template", publish)
	if errors.Is(err, gitsvc.ErrInitialBranchExists) {
		httpx.WriteError(w, http.StatusConflict, "the default branch was initialized by another request")
		return
	}
	if err != nil {
		if !httpx.WriteStorageError(w, err) && !httpx.WriteSecretProtectionError(w, err) && !httpx.WriteBranchApprovalError(w, err) {
			httpx.WriteError(w, http.StatusInternalServerError, "could not commit the service template")
		}
		return
	}
	if h.PushJournal == nil {
		h.RunPushHook(ctx, repo, nil, map[string]string{"refs/heads/" + repo.DefaultBranch: sha}, actor.Username)
	}
	h.Audit(r, "catalog.bootstrap", "repo", repo.ID, repo.Name, map[string]any{"revision": sha})
	httpx.WriteJSON(w, http.StatusCreated, map[string]string{"revision": sha})
}

func (h *Handler) SetRepoServiceCatalog(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	ctx := r.Context()
	actor := auth.FromContext(ctx)
	if !h.Store.CanAdminRepoCtx(ctx, repo, actor.ID, actor.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "repository administrator required")
		return
	}
	if r.Method == http.MethodDelete {
		if err := h.Store.SetServiceCatalogRegistration(ctx, repo.ID, false); err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, "could not remove catalog registration")
			return
		}
		h.Audit(r, "catalog.unregister", "repo", repo.ID, repo.Name, nil)
		w.WriteHeader(http.StatusNoContent)
		return
	}
	entry, err := h.readCatalogEntry(repo)
	if err != nil {
		code := http.StatusUnprocessableEntity
		if entry.Issue == "unavailable" {
			code = http.StatusServiceUnavailable
		}
		httpx.WriteError(w, code, err.Error())
		return
	}
	if err := h.Store.SetServiceCatalogRegistration(ctx, repo.ID, true); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not register catalog component")
		return
	}
	h.Audit(r, "catalog.register", "repo", repo.ID, repo.Name, map[string]any{"revision": entry.Revision})
	httpx.WriteJSON(w, http.StatusOK, repoCatalogEntry{catalogEntry: entry, Registered: true, CanManage: true})
}

func (h *Handler) readCatalogEntry(repo *store.Repo) (catalogEntry, error) {
	out := catalogEntry{Repository: httpx.ToRepoDTO(repo)}
	data, revision, err := h.Git.ReadBranchFile(repo.OwnerUsername, repo.Name, repo.DefaultBranch, catalog.Path, catalog.MaxDescriptorBytes)
	out.Revision = revision
	switch {
	case errors.Is(err, gitsvc.ErrNotFound):
		out.Issue = "missing"
		return out, errors.New("committed catalog-info.yaml is required on the default branch")
	case errors.Is(err, gitsvc.ErrUnusableBranchFile):
		out.Issue = "invalid"
		return out, errors.New("catalog-info.yaml must be a regular file of at most 32 KiB")
	case err != nil:
		out.Issue = "unavailable"
		return out, errors.New("could not read the catalog descriptor")
	}
	out.Component, err = catalog.Parse(data)
	if err != nil {
		out.Issue = "invalid"
	}
	return out, err
}

func (h *Handler) loadCatalogDelivery(w http.ResponseWriter, r *http.Request, repoID int64, out *repoCatalogEntry) bool {
	ctx := r.Context()
	pipelines, err := h.Store.ListPipelines(ctx, repoID, 1)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not load catalog pipelines")
		return false
	}
	if len(pipelines) > 0 {
		pipeline := pipelines[0]
		out.Pipeline = &catalogPipeline{ID: pipeline.ID, Ref: pipeline.Ref, CommitSHA: pipeline.CommitSHA, Status: pipeline.Status}
	}
	deployments, err := h.Store.ListDeployments(ctx, repoID, "", 1)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not load catalog deployments")
		return false
	}
	if len(deployments) > 0 {
		deploy := deployments[0]
		out.Deployment = &catalogDeployment{Environment: deploy.EnvironmentName, CommitSHA: deploy.CommitSHA, State: deploy.State}
		if deploy.ArgoApplication != "" {
			observation, err := h.Store.GetDeploymentDelivery(ctx, deploy.ID)
			if err != nil {
				httpx.WriteError(w, http.StatusInternalServerError, "could not load deployment observation")
				return false
			}
			if observation.ObservedAt != "" {
				out.Deployment.Observation = &observation
			}
		}
	}
	return true
}
