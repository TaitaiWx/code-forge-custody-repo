package http

import (
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"
)

func TestOrganizationCacheQuotaAndPrivateDownloads(t *testing.T) {
	h := newTestHarnessWithDSN(t, os.Getenv("FORGED_TEST_CI_CAPACITY_POSTGRES_URL"))
	ctx := t.Context()
	const password = "forgedtest1234"
	h.createUser("cache-operator", password, true)
	ownerID := h.createUser("cache-org-owner", password, false)
	h.createUser("cache-org-outsider", password, false)
	owner := h.loginAs("cache-org-owner", password)
	operator := h.loginAs("cache-operator", password)
	outsider := h.loginAs("cache-org-outsider", password)
	org, err := h.store.CreateOrg(ctx, "cache-company", "", ownerID)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := h.store.CreateRepoInOrg(ctx, ownerID, org.ID, "project", "", true); err != nil {
		t.Fatal(err)
	}
	const storage = "/api/orgs/cache-company/storage"
	if status, body := h.req(http.MethodPut, storage, operator, map[string]int{"quota_bytes": 8}); status != 204 {
		t.Fatalf("setting storage quota = %d %s", status, body)
	}
	objects := make(memoryObjects)
	app := NewHandler(Deps{Store: h.store, Auth: h.auth, DataDir: t.TempDir(), ReposDir: t.TempDir(), ObjectStorage: objects})
	call := func(handler http.Handler, method, url, body string, sess *session) *httptest.ResponseRecorder {
		t.Helper()
		req := httptest.NewRequest(method, url, strings.NewReader(body))
		if sess != nil {
			req.Header.Set("Cookie", sess.cookieJar)
			req.Header.Set("X-CSRF-Token", sess.csrf)
		}
		w := httptest.NewRecorder()
		handler.ServeHTTP(w, req)
		return w
	}
	const uploadPath = "/api/repos/cache-company/project/ci/cache/upload?os=linux&arch=amd64&key="
	put := func(key, data string, want int) int64 {
		t.Helper()
		w := call(app, http.MethodPost, uploadPath+key, data, owner)
		if w.Code != want {
			t.Errorf("upload %s = %d %s, want %d", key, w.Code, w.Body, want)
			return 0
		}
		if want != 201 {
			return 0
		}
		var payload struct {
			ID int64 `json:"id"`
		}
		if err := json.Unmarshal(w.Body.Bytes(), &payload); err != nil || payload.ID <= 0 {
			t.Fatalf("invalid upload response %s, %v", w.Body, err)
		}
		return payload.ID
	}
	peer := NewHandler(Deps{Store: h.store, Auth: h.auth, DataDir: t.TempDir(), ReposDir: t.TempDir(), ObjectStorage: objects})
	download := func(id int64, sess *session, want int, content string) {
		t.Helper()
		w := call(peer, http.MethodGet, fmt.Sprintf("/api/ci/cache/download/%d", id), "", sess)
		if w.Code != want || (want == 200 && w.Body.String() != content) {
			t.Errorf("download %d = %d %s, want %d %q", id, w.Code, w.Body, want, content)
		}
	}
	first := put("first", "alpha", 201)
	second := put("second", "two", 201)
	download(first, owner, 200, "alpha")
	download(second, owner, 200, "two")
	download(first, nil, 401, "")
	download(first, outsider, 403, "")
	if id := put("first", "omega", 201); id != first {
		t.Errorf("replaced cache id = %d, want %d", id, first)
	}
	put("overflow", "x", 507)
	put("first", "too-big", 507)
	download(first, owner, 200, "omega")
	download(second, owner, 200, "two")
	var usage struct {
		Cache    int64 `json:"cache_bytes"`
		Used     int64 `json:"used_bytes"`
		Reserved int64 `json:"reserved_bytes"`
	}
	if status := h.reqJSON(http.MethodGet, storage, owner, nil, &usage); status != 200 || usage.Cache != 8 || usage.Used != 8 || usage.Reserved != 0 {
		t.Errorf("workspace storage = %d %+v", status, usage)
	}
}
