package store

import (
	"errors"
	"testing"
)

func TestPipelineResourcesResolveWithinRepository(t *testing.T) {
	t.Parallel()
	ctx := t.Context()
	st := newTestStore(t)
	uid, err := st.CreateUser(ctx, "owner", "owner@example.test", "password1234", false)
	if err != nil {
		t.Fatal(err)
	}
	repoID, err := st.CreateRepo(ctx, uid, "repo", "", true)
	if err != nil {
		t.Fatal(err)
	}
	p, err := st.CreatePipeline(ctx, repoID, "abc123", "main", "ci.yml", "push")
	if err != nil {
		t.Fatal(err)
	}
	jobID, err := st.CreateJob(ctx, p.ID, "build", "alpine")
	if err != nil {
		t.Fatal(err)
	}

	if got, err := st.GetRepoPipeline(ctx, repoID, p.ID); err != nil || got.ID != p.ID {
		t.Fatalf("repository pipeline = %+v, %v", got, err)
	}
	if got, err := st.GetRepoJob(ctx, repoID, jobID); err != nil || got.PipelineID != p.ID {
		t.Fatalf("repository job = %+v, %v", got, err)
	}
	if _, err := st.GetRepoPipeline(ctx, 0, p.ID); !errors.Is(err, ErrNotFound) {
		t.Fatalf("missing repository pipeline: %v", err)
	}
	if _, err := st.GetRepoJob(ctx, 0, jobID); !errors.Is(err, ErrNotFound) {
		t.Fatalf("missing repository job: %v", err)
	}
}

func TestDeploymentObservationRequiresApproval(t *testing.T) {
	t.Parallel()
	ctx := t.Context()
	st := newTestStore(t)
	uid, err := st.CreateUser(ctx, "owner", "owner@example.test", "password1234", false)
	if err != nil {
		t.Fatal(err)
	}
	repoID, err := st.CreateRepo(ctx, uid, "repo", "", true)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := st.UpsertEnvironment(ctx, Environment{RepoID: repoID, Name: "invalid", BranchPattern: "["}); !errors.Is(err, ErrInvalidEnvironmentBranchPattern) {
		t.Fatalf("invalid environment branch glob: %v", err)
	}
	env, err := st.UpsertEnvironment(ctx, Environment{
		RepoID: repoID, Name: "prod", RequireApproval: true, BranchPattern: "release/*",
	})
	if err != nil {
		t.Fatal(err)
	}
	const pinnedRevision = "9cd3f93e7519c720a9833ed842c941b0329c3dca"
	body := Deployment{
		RepoID: repoID, EnvironmentID: env.ID, CommitSHA: "abc123", State: "in_progress",
		GitOpsRevision: pinnedRevision, ArgoApplication: "app-prod", ArgoNamespace: "argocd", ArgoProject: "platform",
	}
	if _, err := st.CreateDeployment(ctx, body); !errors.Is(err, ErrDeploymentBranchRestricted) {
		t.Fatalf("deployment without a protected branch: %v", err)
	}
	body.Branch = "refs/heads/release/stable"
	deployment, err := st.CreateDeployment(ctx, body)
	if err != nil {
		t.Fatal(err)
	}
	if deployment.State != "pending" || deployment.EnvironmentName != "prod" || deployment.Branch != "release/stable" {
		t.Fatalf("protected deployment record = %+v", deployment)
	}

	if err := st.ReportDeploymentState(ctx, repoID, deployment.ID, "success", ""); !errors.Is(err, ErrNotFound) {
		t.Fatalf("unapproved observation: %v", err)
	}
	if err := st.BeginDeploymentSync(ctx, repoID, deployment.ID, pinnedRevision); !errors.Is(err, ErrNotFound) {
		t.Fatalf("unapproved delivery reservation: %v", err)
	}
	if err := st.ApproveDeployment(ctx, repoID, deployment.ID, uid, "owner"); err != nil {
		t.Fatal(err)
	}
	restricted := *env
	restricted.BranchPattern = "main"
	if _, err := st.UpsertEnvironment(ctx, restricted); err != nil {
		t.Fatal(err)
	}
	if err := st.BeginDeploymentSync(ctx, repoID, deployment.ID, pinnedRevision); !errors.Is(err, ErrDeploymentBranchRestricted) {
		t.Fatalf("delivery after branch policy changed: %v", err)
	}
	if _, err := st.UpsertEnvironment(ctx, *env); err != nil {
		t.Fatal(err)
	}
	if err := st.RecordDeploymentObservation(ctx, deployment.ID, DeploymentDelivery{SyncStatus: "OutOfSync"}); err != nil {
		t.Fatal(err)
	}
	if err := st.BeginDeploymentSync(ctx, repoID, deployment.ID, pinnedRevision); err != nil {
		t.Fatal(err)
	}
	if err := st.FinishDeploymentSync(ctx, deployment.ID, false); err != nil {
		t.Fatal(err)
	}
	if err := st.BeginDeploymentSync(ctx, repoID, deployment.ID, pinnedRevision); !errors.Is(err, ErrNotFound) {
		t.Fatalf("repeat delivery reservation after ambiguous result: %v", err)
	}
	if err := st.RecordDeploymentObservation(ctx, deployment.ID, DeploymentDelivery{
		SyncStatus: "Synced", HealthStatus: "Healthy", Revision: pinnedRevision,
	}); err != nil {
		t.Fatal(err)
	}
	delivery, err := st.GetDeploymentDelivery(ctx, deployment.ID)
	if err != nil || delivery.SyncRequest != "unknown" || delivery.SyncStatus != "Synced" || delivery.Revision != pinnedRevision {
		t.Fatalf("delivery status = %+v, %v", delivery, err)
	}
	if err := st.ReportDeploymentState(ctx, repoID, deployment.ID, "success", ""); err != nil {
		t.Fatal(err)
	}
	if err := st.ReportDeploymentState(ctx, repoID, deployment.ID, "success", ""); err != nil {
		t.Fatalf("repeat success observation: %v", err)
	}
	if err := st.ReportDeploymentState(ctx, repoID, deployment.ID, "failed", ""); !errors.Is(err, ErrNotFound) {
		t.Fatalf("contradictory terminal observation: %v", err)
	}
	got, err := st.GetRepoDeployment(ctx, repoID, deployment.ID)
	if err != nil || got.State != "success" || got.ApprovedBy != uid || got.FinishedAt.IsZero() {
		t.Fatalf("completed deployment = %+v, %v", got, err)
	}
}

func TestMigrationClearsUnconfirmedDeploymentRevision(t *testing.T) {
	t.Parallel()
	ctx := t.Context()
	st := newTestStore(t)
	owner, err := st.CreateUser(ctx, "owner", "owner@example.test", "password1234", false)
	if err != nil {
		t.Fatal(err)
	}
	repo, err := st.CreateRepo(ctx, owner, "repo", "", true)
	if err != nil {
		t.Fatal(err)
	}
	env, err := st.UpsertEnvironment(ctx, Environment{RepoID: repo, Name: "prod", RequireApproval: true})
	if err != nil {
		t.Fatal(err)
	}
	const revision = "9cd3f93e7519c720a9833ed842c941b0329c3dca"
	deployment, err := st.CreateDeployment(ctx, Deployment{RepoID: repo, EnvironmentID: env.ID, CommitSHA: revision,
		GitOpsRevision: revision, ArgoProject: "platform", ArgoNamespace: "argocd", ArgoApplication: "demo"})
	if err != nil {
		t.Fatal(err)
	}
	if err := st.ApproveDeployment(ctx, repo, deployment.ID, owner, "owner"); err != nil {
		t.Fatal(err)
	}
	if err := st.BeginDeploymentSync(ctx, repo, deployment.ID, revision); err != nil {
		t.Fatal(err)
	}
	if err := st.FinishDeploymentSync(ctx, deployment.ID, true); err != nil {
		t.Fatal(err)
	}
	if err := st.RecordDeploymentObservation(ctx, deployment.ID, DeploymentDelivery{
		SyncStatus: "Synced", HealthStatus: "Healthy", Revision: revision,
	}); err != nil {
		t.Fatal(err)
	}
	// The preceding schema stored a comparison revision in the same column.
	if _, err := st.DB().ExecContext(ctx, `DELETE FROM schema_version WHERE version = 59`); err != nil {
		t.Fatal(err)
	}
	if err := st.Migrate(ctx); err != nil {
		t.Fatal(err)
	}
	delivery, err := st.GetDeploymentDelivery(ctx, deployment.ID)
	if err != nil || delivery.Revision != "" || delivery.SyncRequest != "submitted" ||
		delivery.HealthStatus != "Healthy" || delivery.ObservedAt == "" {
		t.Fatalf("migrated delivery = %+v, %v", delivery, err)
	}
	got, err := st.GetRepoDeployment(ctx, repo, deployment.ID)
	if err != nil || got.ApprovedBy != owner || got.GitOpsRevision != revision {
		t.Fatalf("migrated deployment = %+v, %v", got, err)
	}
}

func TestRepositoryAdministrationUsesOrganizationRole(t *testing.T) {
	t.Parallel()
	ctx := t.Context()
	st := newTestStore(t)
	ownerID, err := st.CreateUser(ctx, "owner", "owner@example.test", "password1234", false)
	if err != nil {
		t.Fatal(err)
	}
	writerID, err := st.CreateUser(ctx, "writer", "writer@example.test", "password1234", false)
	if err != nil {
		t.Fatal(err)
	}
	org, err := st.CreateOrg(ctx, "team", "", ownerID)
	if err != nil {
		t.Fatal(err)
	}
	repoID, err := st.CreateRepoInOrg(ctx, ownerID, org.ID, "repo", "", true)
	if err != nil {
		t.Fatal(err)
	}
	repo, err := st.GetRepoByID(ctx, repoID)
	if err != nil {
		t.Fatal(err)
	}
	if err := st.AddOrgMember(ctx, org.ID, writerID, OrgRoleMember); err != nil {
		t.Fatal(err)
	}
	if !st.CanWrite(ctx, repo, writerID, false) || st.CanAdminRepoCtx(ctx, repo, writerID, false) {
		t.Fatal("organization member should have write access without administrative privileges")
	}
	if err := st.AddOrgMember(ctx, org.ID, writerID, OrgRoleAdmin); err != nil {
		t.Fatal(err)
	}
	if !st.CanAdminRepoCtx(ctx, repo, writerID, false) {
		t.Fatal("organization admin should have administrative privileges")
	}
}
