package registry

import (
	"bytes"
	"crypto/sha256"
	"fmt"
	"mime/multipart"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/fengwenxuan/forged/internal/store"
)

func TestDockerBlobAndManifestScopeFollowsPackage(t *testing.T) {
	bs, st, alice, _ := authedAsOwner(t)
	bobID, err := st.CreateUser(t.Context(), "bob", "bob@example.test", "bobpass12345", false)
	if err != nil {
		t.Fatal(err)
	}
	bob := &store.User{Username: "bob", ID: bobID}
	h := NewDockerHandler(bs, st, packageTestAuth(alice, bob))
	digest := func(body string) string { return fmt.Sprintf("sha256:%x", sha256.Sum256([]byte(body))) }
	const layer = "private image layer"
	layerID := digest(layer)
	root := fmt.Sprintf(`{"schemaVersion":2,"layers":[{"digest":%q}]}`, layerID)
	packageRequest(t, h, alice, "POST", "/v2/alice/image/blobs/uploads/?digest="+layerID, layer, 201)
	packageRequest(t, h, alice, "PUT", "/v2/alice/image/manifests/latest", root, 201)
	packageRequest(t, h, alice, "GET", "/v2/alice/image/blobs/"+layerID, "", 200)
	packageRequest(t, h, alice, "GET", "/v2/alice/image/manifests/"+digest(root), "", 200)
	packageRequest(t, h, bob, "POST", "/v2/bob/image/blobs/uploads/", "", 202)
	packageRequest(t, h, bob, "HEAD", "/v2/bob/image/blobs/"+layerID, "", 404)
	packageRequest(t, h, bob, "GET", "/v2/bob/image/manifests/"+digest(root), "", 404)
	packageRequest(t, h, bob, "PUT", "/v2/bob/image/manifests/latest", root, 400)
	packageRequest(t, h, bob, "POST", "/v2/bob/image/blobs/uploads/?digest="+layerID, layer, 201)
	packageRequest(t, h, bob, "PUT", "/v2/bob/image/manifests/latest", root, 201)
}

func TestDockerReadsLegacyManifestAndLayersThroughTheirPackage(t *testing.T) {
	h, bs, st, owner := dockerHandlerWithAuthedOwner(t)
	pkg, err := st.UpsertPackage(t.Context(), owner, "alice", "docker", "", "legacy")
	if err != nil {
		t.Fatal(err)
	}
	layer, _, err := bs.WriteBlob(strings.NewReader("legacy layer"))
	if err != nil {
		t.Fatal(err)
	}
	child := fmt.Sprintf(`{"schemaVersion":2,"layers":[{"digest":%q}]}`, layer)
	childID, _, err := bs.WriteBlob(strings.NewReader(child))
	if err != nil {
		t.Fatal(err)
	}
	index := fmt.Sprintf(`{"schemaVersion":2,"manifests":[{"digest":%q}]}`, childID)
	digest, size, err := bs.WriteBlob(strings.NewReader(index))
	if err != nil {
		t.Fatal(err)
	}
	if _, err := st.UpsertPackageVersion(t.Context(), pkg.ID, "latest", digest, index, size, owner); err != nil {
		t.Fatal(err)
	}
	packageRequest(t, h, nil, "GET", "/v2/alice/legacy/manifests/latest", "", 200)
	packageRequest(t, h, nil, "GET", "/v2/alice/legacy/manifests/"+childID, "", 200)
	packageRequest(t, h, nil, "GET", "/v2/alice/legacy/blobs/"+layer, "", 200)
}

func TestOrganizationRegistryPackagesSurvivePublisherRemoval(t *testing.T) {
	bs, st, alice, _ := authedAsOwner(t)
	ctx := t.Context()
	createUser := func(name string) *store.User {
		t.Helper()
		id, err := st.CreateUser(ctx, name, name+"@example.test", "forgedtest1234", false)
		if err != nil {
			t.Fatal(err)
		}
		return &store.User{ID: id, Username: name}
	}
	publisher := createUser("publisher")
	member := createUser("reader")
	outsider := createUser("outsider")
	org, err := st.CreateOrg(ctx, "acme", "", alice.ID)
	if err != nil {
		t.Fatal(err)
	}
	if err := st.AddOrgMember(ctx, org.ID, publisher.ID, store.OrgRoleAdmin); err != nil {
		t.Fatal(err)
	}
	if err := st.AddOrgMember(ctx, org.ID, member.ID, store.OrgRoleMember); err != nil {
		t.Fatal(err)
	}
	authenticate := packageTestAuth(alice, publisher, member, outsider)
	const layer = "organization image layer"
	digest := fmt.Sprintf("sha256:%x", sha256.Sum256([]byte(layer)))
	const mavenPath = "/api/registry/maven/acme/com/example/library/1.0/library-1.0.jar"
	const npmPath = "/api/registry/npm/acme/library"
	const npmBody = `{"versions":{"1.0.0":{}},"_attachments":{"library.tgz":{"data":"cGFja2FnZQ=="}}}`
	docker := NewDockerHandler(bs, st, authenticate)
	maven := NewMavenHandler(bs, st, authenticate)
	npm := NewNpmHandler(bs, st, authenticate)
	pypi := NewPyPIHandler(bs, st, authenticate)

	packageRequest(t, docker, member, "POST", "/v2/acme/image/blobs/uploads/", "", 403)
	packageRequest(t, docker, publisher, "POST", "/v2/acme/image/blobs/uploads/?digest="+digest, layer, 201)
	packageRequest(t, docker, member, "GET", "/v2/acme/image/blobs/"+digest, "", 200)
	packageRequest(t, docker, outsider, "GET", "/v2/acme/image/blobs/"+digest, "", 401)
	packageRequest(t, maven, publisher, "PUT", mavenPath, "package", 201)
	packageRequest(t, maven, member, "GET", mavenPath, "", 200)
	packageRequest(t, maven, outsider, "GET", mavenPath, "", 401)
	packageRequest(t, npm, publisher, "PUT", "/api/registry/npm/@acme%2Flibrary", npmBody, 201)
	packageRequest(t, npm, member, "GET", npmPath, "", 200)
	packageRequest(t, npm, outsider, "GET", npmPath, "", 401)
	packageRequest(t, npm, alice, "PUT", "/api/registry/npm/alice/library", npmBody, 201)
	packageRequest(t, npm, member, "GET", "/api/registry/npm/alice/library", "", 401)
	var form bytes.Buffer
	multipartWriter := multipart.NewWriter(&form)
	for field, value := range map[string]string{"name": "library", "version": "1.0"} {
		if err := multipartWriter.WriteField(field, value); err != nil {
			t.Fatal(err)
		}
	}
	file, err := multipartWriter.CreateFormFile("content", "library-1.0.tar.gz")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := file.Write([]byte("python package")); err != nil {
		t.Fatal(err)
	}
	if err := multipartWriter.Close(); err != nil {
		t.Fatal(err)
	}
	pyRequest := httptest.NewRequest(http.MethodPost, "/api/registry/pypi/acme/", &form)
	pyRequest.Header.Set("Content-Type", multipartWriter.FormDataContentType())
	pyRequest.Header.Set("Authorization", publisher.Username)
	w := httptest.NewRecorder()
	pypi.ServeHTTP(w, pyRequest)
	if w.Code != http.StatusOK {
		t.Errorf("organization PyPI upload = %d %s", w.Code, w.Body)
	}
	const wheel = "/api/registry/pypi/files/acme/library/library-1.0.tar.gz"
	packageRequest(t, pypi, member, "GET", wheel, "", 200)
	packageRequest(t, pypi, outsider, "GET", wheel, "", 401)

	if err := st.SoftDeleteUser(ctx, publisher.ID); err != nil {
		t.Fatal(err)
	}
	packageRequest(t, maven, alice, "GET", mavenPath, "", 200)
	packageRequest(t, npm, member, "GET", npmPath, "", 200)
	if err := st.RemoveOrgMember(ctx, org.ID, member.ID); err != nil {
		t.Fatal(err)
	}
	packageRequest(t, npm, member, "GET", npmPath, "", 401)
}

func TestOrganizationPackageQuotaDeduplicatesAcrossRegistries(t *testing.T) {
	bs, st, owner, _ := authedAsOwner(t)
	ctx := t.Context()
	org, err := st.CreateOrg(ctx, "acme", "", owner.ID)
	if err != nil {
		t.Fatal(err)
	}
	child, err := st.CreateSubgroup(ctx, org.ID, "delivery", "", owner.ID)
	if err != nil {
		t.Fatal(err)
	}
	if err := st.SetOrgStorageQuota(ctx, org.ID, 9); err != nil {
		t.Fatal(err)
	}
	auth := packageTestAuth(owner)
	docker := NewDockerHandler(bs, st, auth)
	maven := NewMavenHandler(bs, st, auth)
	layer := fmt.Sprintf("sha256:%x", sha256.Sum256([]byte("123456")))
	overflow := fmt.Sprintf("sha256:%x", sha256.Sum256([]byte("overflow")))
	packageRequest(t, docker, owner, "POST", "/v2/acme/image/blobs/uploads/?digest="+layer, "123456", 201)
	packageRequest(t, maven, owner, "PUT", "/api/registry/maven/"+child.Name+"/com/example/library/1.0/library.jar", "123456", 201)
	packageRequest(t, maven, owner, "PUT", "/api/registry/maven/acme/com/example/another/1.0/another.jar", "abc", 201)
	packageRequest(t, docker, owner, "POST", "/v2/acme/image/blobs/uploads/?digest="+overflow, "overflow", 507)
	packageRequest(t, docker, owner, "HEAD", "/v2/acme/image/blobs/"+overflow, "", 404)
	if _, exists := bs.HasBlob(overflow); exists {
		t.Error("rejected upload installed a new disk object")
	}
	usage, err := st.GetOrgStorageUsage(ctx, org.ID)
	if err != nil || usage.UsedBytes != 9 || usage.PackageBytes != 9 {
		t.Fatalf("organization storage = %+v, %v", usage, err)
	}
}

func packageTestAuth(users ...*store.User) func(r *http.Request) (*store.User, bool) {
	return func(r *http.Request) (*store.User, bool) {
		name := r.Header.Get("Authorization")
		for _, u := range users {
			if u.Username == name {
				return u, true
			}
		}
		return nil, false
	}
}

func packageRequest(t *testing.T, h http.Handler, user *store.User, method, path, body string, expected int) {
	t.Helper()
	r := httptest.NewRequest(method, path, strings.NewReader(body))
	if user != nil {
		r.Header.Set("Authorization", user.Username)
	}
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != expected {
		t.Errorf("%s %s = %d %s, want %d", method, path, w.Code, w.Body, expected)
	}
}
