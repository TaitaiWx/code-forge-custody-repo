package pipeline

import (
	"context"
	"net/http"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/argocd"
	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

type deliveryResponse struct {
	store.DeploymentDelivery
	Provider        string `json:"provider"`
	Application     string `json:"application"`
	DesiredRevision string `json:"desired_revision,omitempty"`
	Ready           bool   `json:"ready"`
	CanSync         bool   `json:"can_sync"`
}

// ObserveDelivery reads authenticated executor health without changing the
// status reported by CI or a deployment job.
func (h *Handler) ObserveDelivery(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	d, ok := h.loadDeployment(w, r, repo.ID)
	if !ok {
		return
	}
	binding, ok := h.deliveryBinding(w, repo, d)
	if !ok {
		return
	}
	ctx := r.Context()
	observation, err := h.ArgoCD.Observe(ctx, binding)
	if err != nil {
		httpx.WriteError(w, http.StatusBadGateway, "could not read the configured Argo CD application")
		return
	}
	err = h.Store.RecordDeploymentObservation(ctx, d.ID, store.DeploymentDelivery{
		SyncStatus: observation.Sync, HealthStatus: observation.Health, Revision: observation.Revision,
		OperationPhase: observation.OperationPhase,
	})
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not record deployment observation")
		return
	}
	delivery, err := h.Store.GetDeploymentDelivery(ctx, d.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not load deployment delivery")
		return
	}
	u := auth.FromContext(ctx)
	canSync := u != nil && h.Store.CanAdminRepoCtx(ctx, repo, u.ID, u.IsAdmin) &&
		canRequestSync(binding, d) && delivery.SyncRequest == "" && observation.SupportsPinning &&
		!observation.OperationInProgress
	if canSync {
		env, err := h.Store.GetEnvironment(ctx, repo.ID, d.EnvironmentName)
		canSync = err == nil && env.ID == d.EnvironmentID && env.AllowsBranch(d.Branch)
	}
	ready := !observation.OperationInProgress && observation.Sync == "Synced" && observation.Health == "Healthy" &&
		d.GitOpsRevision != "" && strings.EqualFold(d.GitOpsRevision, observation.Revision)
	writeDelivery(w, d, binding, delivery, ready, canSync, http.StatusOK)
}

// SyncDelivery sends one command for the exact revision approved in Forge.
func (h *Handler) SyncDelivery(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepoAdmin(w, r)
	if !ok {
		return
	}
	d, ok := h.loadDeployment(w, r, repo.ID)
	if !ok {
		return
	}
	binding, ok := h.deliveryBinding(w, repo, d)
	if !ok {
		return
	}
	if !canRequestSync(binding, d) {
		httpx.WriteError(w, http.StatusConflict, "sync requires a mapped environment with sync permission and an approved GitOps revision")
		return
	}
	ctx := r.Context()
	observation, err := h.ArgoCD.Observe(ctx, binding)
	if err != nil {
		httpx.WriteError(w, http.StatusBadGateway, "could not verify the configured Argo CD application")
		return
	}
	if !observation.SupportsPinning || observation.OperationInProgress {
		httpx.WriteError(w, http.StatusConflict, "Argo CD sync requires an idle single-source Git application with auto-sync disabled")
		return
	}
	if err := h.Store.BeginDeploymentSync(ctx, repo.ID, d.ID, d.GitOpsRevision); err != nil {
		writeDeploymentTransitionError(w, err)
		return
	}

	err = h.ArgoCD.Sync(ctx, binding, d.GitOpsRevision)
	recordCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
	defer cancel()
	if finishErr := h.Store.FinishDeploymentSync(recordCtx, d.ID, err == nil); finishErr != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "sync was reserved, but the outcome could not be recorded")
		return
	}
	h.Audit(r, "deployment.argocd.sync", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"deployment_id": d.ID, "application": binding.Application, "revision": d.GitOpsRevision, "submitted": err == nil})
	if err != nil {
		httpx.WriteError(w, http.StatusBadGateway, "Argo CD sync outcome is unconfirmed. Check live delivery status before creating another deployment.")
		return
	}
	delivery, err := h.Store.GetDeploymentDelivery(recordCtx, d.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "Argo CD accepted the command, but delivery status could not be loaded")
		return
	}
	writeDelivery(w, d, binding, delivery, false, false, http.StatusAccepted)
}

func (h *Handler) deliveryBinding(w http.ResponseWriter, repo *store.Repo, d *store.Deployment) (argocd.Binding, bool) {
	binding, ok := h.ArgoCD.Binding(repo.ID, repo.OwnerUsername, repo.Name, d.EnvironmentName)
	if !ok {
		httpx.WriteError(w, http.StatusNotFound, "deployment integration not configured")
		return argocd.Binding{}, false
	}
	if d.ArgoApplication != "" && (d.ArgoApplication != binding.Application ||
		d.ArgoNamespace != binding.Namespace || d.ArgoProject != binding.Project) {
		httpx.WriteError(w, http.StatusConflict, "the configured Argo CD target changed after this deployment was created")
		return argocd.Binding{}, false
	}
	return binding, true
}

func canRequestSync(binding argocd.Binding, d *store.Deployment) bool {
	return binding.AllowSync && d.ApprovedBy > 0 && d.State == "in_progress" &&
		d.ArgoApplication != "" && argocd.IsRevision(d.GitOpsRevision)
}

func writeDelivery(w http.ResponseWriter, d *store.Deployment, binding argocd.Binding,
	state store.DeploymentDelivery, ready, canSync bool, status int) {
	httpx.WriteJSON(w, status, deliveryResponse{
		DeploymentDelivery: state, Provider: "argocd", Application: binding.Application,
		DesiredRevision: d.GitOpsRevision, Ready: ready, CanSync: canSync,
	})
}
