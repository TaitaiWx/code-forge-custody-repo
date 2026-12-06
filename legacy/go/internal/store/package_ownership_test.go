package store

import (
	"errors"
	"fmt"
	"sync/atomic"
	"testing"
)

func TestMigration_PackageOwnershipPreservesPersonalPackagesAndUploads(t *testing.T) {
	st, _ := openTestDB(t)
	seedSchemaBefore(t, st, 44)
	ctx := t.Context()
	owner, err := st.CreateUser(ctx, "legacy-registry-owner", "legacy-registry@example.test", "forgedtest1234", false)
	if err != nil {
		t.Fatal(err)
	}
	stamp := nowUTC()
	pkgID, err := insertID(ctx, st.DB(), `INSERT INTO packages
		(owner_id, owner_login, registry, name, created_at, updated_at) VALUES (?, 'legacy-registry-owner', 'docker', 'app', ?, ?)`,
		owner, stamp, stamp)
	if err != nil {
		t.Fatal(err)
	}
	version, err := st.UpsertPackageVersion(ctx, pkgID, "latest", "fixture", "manifest", 7, owner)
	if err != nil {
		t.Fatal(err)
	}
	upload, err := st.StartUpload(ctx, "docker", owner, pkgID)
	if err != nil {
		t.Fatal(err)
	}
	if err := st.Migrate(ctx); err != nil {
		t.Fatal(err)
	}
	pkg, err := st.GetPackage(ctx, "legacy-registry-owner", "docker", "", "app")
	if err != nil || pkg.ID != pkgID || pkg.OwnerID != owner || pkg.OrgID != nil {
		t.Fatalf("upgraded package = %+v, %v", pkg, err)
	}
	got, err := st.GetPackageVersion(ctx, pkgID, "latest")
	if err != nil || got.ID != version.ID || got.Digest != version.Digest {
		t.Fatalf("upgraded version = %+v, %v", got, err)
	}
	if found, err := st.PackageUploadExists(ctx, upload); err != nil || !found {
		t.Fatalf("upload retained = %v, %v", found, err)
	}
}

func TestOrganizationConcurrentPackageWritesShareRepoQuota(t *testing.T) {
	st := newTestStore(t)
	ctx := t.Context()
	owner, err := st.CreateUser(ctx, "quota-package-owner", "quota-package@example.test", "forgedtest1234", false)
	if err != nil {
		t.Fatal(err)
	}
	org, err := st.CreateOrg(ctx, "quota-packages", "", owner)
	if err != nil {
		t.Fatal(err)
	}
	child, err := st.CreateSubgroup(ctx, org.ID, "quota-child", "", owner)
	if err != nil {
		t.Fatal(err)
	}
	repo, err := st.CreateRepoInOrg(ctx, owner, org.ID, "project", "", true)
	if err != nil {
		t.Fatal(err)
	}
	if err := st.SetOrgStorageQuota(ctx, org.ID, 10); err != nil {
		t.Fatal(err)
	}
	_, release, err := st.ReserveStorage(ctx, repo, 4, "")
	if err != nil {
		t.Fatal(err)
	}
	defer release()
	var packages []int64
	for i := range 4 {
		ns := org.Name
		if i%2 == 0 {
			ns = child.Name
		}
		p, err := st.PublishPackage(ctx, &User{ID: owner}, ns, "docker", "", fmt.Sprint(i))
		if err != nil {
			t.Fatal(err)
		}
		packages = append(packages, p.ID)
	}
	start := make(chan struct{})
	finished := make(chan error, len(packages))
	var installs atomic.Int64
	for _, packageID := range packages {
		go func() {
			<-start
			digest := fmt.Sprintf("sha256:%064x", packageID)
			finished <- st.RecordOCIBlob(ctx, packageID, digest, 4, func() error {
				installs.Add(1)
				return nil
			})
		}()
	}
	close(start)
	var admitted int
	for range packages {
		if err := <-finished; err == nil {
			admitted++
		} else if !errors.Is(err, ErrStorageQuotaExceeded) {
			t.Errorf("write was refused with %v", err)
		}
	}
	if admitted != 1 || installs.Load() != 1 {
		t.Fatalf("admitted %d uploads, installed %d blobs", admitted, installs.Load())
	}
	u, err := st.GetOrgStorageUsage(ctx, org.ID)
	if err != nil || u.PackageBytes != 4 || u.UsedBytes != 4 || u.ReservedBytes != 4 {
		t.Fatalf("organization usage %+v, %v", u, err)
	}
}
