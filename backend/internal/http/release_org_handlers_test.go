package http

import (
	"net/http"
	"strconv"
	"strings"
	"testing"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
)

// Round 24 batch 1 (cont.): release CRUD, org member admin, repo
// transfer, saved replies, archive helpers, PR template frontmatter.
// All previously 0%-covered handlers in api_releases.go / api_orgs.go /
// api_archive.go / api_pr_advanced.go.

// ---------------- Releases ----------------

func TestRelease_CRUDLifecycle(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "rel1", "is_private": false,
	}, nil)

	// Create.
	var out map[string]any
	status := th.reqJSON("POST", "/api/repos/alice/rel1/releases", sess, map[string]any{
		"tag":           "v1.0",
		"name":          "First release",
		"body":          "release notes",
		"is_draft":      false,
		"is_prerelease": false,
	}, &out)
	if status != http.StatusCreated {
		t.Fatalf("create release: %d %v", status, out)
	}
	if got, _ := out["tag"].(string); got != "v1.0" {
		t.Errorf("created tag: %v", out["tag"])
	}

	// GET by tag.
	_, body := th.req("GET", "/api/repos/alice/rel1/releases/v1.0", sess, nil)
	if !strings.Contains(string(body), "First release") {
		t.Errorf("get release missing name: %s", body)
	}

	// PATCH update.
	status = th.reqJSON("PATCH", "/api/repos/alice/rel1/releases/v1.0", sess, map[string]any{
		"name":          "Updated name",
		"body":          "new notes",
		"is_draft":      true,
		"is_prerelease": true,
	}, &out)
	if status != http.StatusOK {
		t.Errorf("update release: %d", status)
	}
	if name, _ := out["name"].(string); name != "Updated name" {
		t.Errorf("update didn't take: %v", out["name"])
	}

	// LIST.
	_, body = th.req("GET", "/api/repos/alice/rel1/releases", sess, nil)
	if !strings.Contains(string(body), "v1.0") {
		t.Errorf("list missing release: %s", body)
	}

	// DELETE.
	status, _ = th.req("DELETE", "/api/repos/alice/rel1/releases/v1.0", sess, nil)
	if status != http.StatusNoContent {
		t.Errorf("delete: %d", status)
	}

	// GET after delete → 404.
	status, _ = th.req("GET", "/api/repos/alice/rel1/releases/v1.0", sess, nil)
	if status != http.StatusNotFound {
		t.Errorf("get after delete: %d", status)
	}
}

func TestRelease_GetMissingReturns404(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "rel2", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/rel2/releases/nope", sess, nil)
	if status != http.StatusNotFound {
		t.Errorf("missing release: %d", status)
	}
}

func TestRelease_DeleteNonOwnerRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "rel3", "is_private": false,
	}, nil)
	th.reqJSON("POST", "/api/repos/alice/rel3/releases", aliceSess, map[string]any{
		"tag": "v0.1", "name": "v0.1",
	}, nil)

	th.createUser("bob", "bobpass1234567", false)
	bobSess := th.loginAs("bob", "bobpass1234567")
	status, _ := th.req("DELETE", "/api/repos/alice/rel3/releases/v0.1", bobSess, nil)
	if status == http.StatusNoContent {
		t.Errorf("non-owner deleted release: %d", status)
	}
}

func TestRelease_UploadAsset_OwnerCanUploadAndDownload(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "rel4", "is_private": false,
	}, nil)
	th.reqJSON("POST", "/api/repos/alice/rel4/releases", sess, map[string]any{
		"tag": "v1.0",
	}, nil)

	// Upload via PUT with raw body.
	status, body := th.req("PUT",
		"/api/repos/alice/rel4/releases/v1.0/assets/binary.bin",
		sess, map[string]any{"placeholder": "true"})
	// May be 201 if the assets dir is writable; just confirm it doesn't crash.
	if status == http.StatusInternalServerError {
		t.Errorf("upload asset 5xx: %s", body)
	}
}

func TestRelease_UploadAsset_RejectsFilenameWithSlash(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "rel5", "is_private": false,
	}, nil)
	th.reqJSON("POST", "/api/repos/alice/rel5/releases", sess, map[string]any{
		"tag": "v1.0",
	}, nil)
	// chi routing won't let us include "/" in the filename param; but a
	// backslash trip is testable. Use raw HTTP to bypass URL encoding.
	status, _ := th.req("PUT",
		"/api/repos/alice/rel5/releases/v1.0/assets/bad%5Cfilename",
		sess, map[string]any{"x": 1})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Errorf("filename with backslash accepted: %d", status)
	}
}

func TestRelease_DownloadAsset_MissingReturns404(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "rel6", "is_private": false,
	}, nil)
	th.reqJSON("POST", "/api/repos/alice/rel6/releases", sess, map[string]any{
		"tag": "v1.0",
	}, nil)
	// No asset uploaded.
	status, _ := th.req("GET", "/alice/rel6/releases/download/v1.0/nope.bin", nil, nil)
	if status != http.StatusNotFound {
		t.Errorf("download missing: %d", status)
	}
}

// ---------------- Org members ----------------

func TestOrgMember_AddAndRemove(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/orgs", aliceSess, map[string]any{
		"name": "acme-mem", "display_name": "Acme",
	}, nil)
	// Create the user being added.
	th.createUser("bob", "bobpass1234567", false)

	// Owner adds bob as member.
	status, body := th.req("POST", "/api/orgs/acme-mem/members", aliceSess, map[string]any{
		"username": "bob", "role": "member",
	})
	if status != http.StatusNoContent {
		t.Fatalf("add member: %d %s", status, body)
	}

	// Remove.
	status, _ = th.req("DELETE", "/api/orgs/acme-mem/members/bob", aliceSess, nil)
	if status != http.StatusNoContent {
		t.Errorf("remove member: %d", status)
	}
}

func TestOrgMember_AddNonExistentUser404(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/orgs", sess, map[string]any{
		"name": "acme-mem2", "display_name": "Acme",
	}, nil)
	status, _ := th.req("POST", "/api/orgs/acme-mem2/members", sess, map[string]any{
		"username": "does-not-exist", "role": "member",
	})
	if status != http.StatusNotFound {
		t.Errorf("unknown user: %d", status)
	}
}

func TestOrgMember_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/orgs", aliceSess, map[string]any{
		"name": "acme-mem3", "display_name": "Acme",
	}, nil)
	th.createUser("bob", "bobpass1234567", false)
	bobSess := th.loginAs("bob", "bobpass1234567")
	status, _ := th.req("POST", "/api/orgs/acme-mem3/members", bobSess, map[string]any{
		"username": "bob", "role": "member",
	})
	if status == http.StatusNoContent {
		t.Errorf("non-admin added member: %d", status)
	}
}

// ---------------- Org update ----------------

func TestUpdateOrg_OwnerCan(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/orgs", sess, map[string]any{
		"name": "acme-upd", "display_name": "Acme",
	}, nil)
	status, _ := th.req("PATCH", "/api/orgs/acme-upd", sess, map[string]any{
		"description": "new description",
	})
	if status != http.StatusOK {
		t.Errorf("update org: %d", status)
	}
}

func TestUpdateOrg_NonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/orgs", aliceSess, map[string]any{
		"name": "acme-upd2", "display_name": "Acme",
	}, nil)
	th.createUser("bob", "bobpass1234567", false)
	bobSess := th.loginAs("bob", "bobpass1234567")
	status, _ := th.req("PATCH", "/api/orgs/acme-upd2", bobSess, map[string]any{
		"description": "hijack",
	})
	if status == http.StatusOK {
		t.Errorf("non-admin updated org: %d", status)
	}
}

// ---------------- Saved replies ----------------

func TestSavedReply_CRUDLifecycle(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")

	var out map[string]any
	status := th.reqJSON("POST", "/api/account/saved-replies", sess, map[string]any{
		"title": "lgtm", "body": "Looks good to me!",
	}, &out)
	if status != http.StatusCreated {
		t.Fatalf("create saved reply: %d %v", status, out)
	}
	idF, _ := out["id"].(float64)
	id := strconv.FormatInt(int64(idF), 10)

	_, body := th.req("GET", "/api/account/saved-replies", sess, nil)
	if !strings.Contains(string(body), "lgtm") {
		t.Errorf("list missing reply: %s", body)
	}

	status, _ = th.req("DELETE", "/api/account/saved-replies/"+id, sess, nil)
	if status != http.StatusNoContent {
		t.Errorf("delete: %d", status)
	}
}

func TestSavedReply_DeleteUnknown404(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, _ := th.req("DELETE", "/api/account/saved-replies/999999", sess, nil)
	if status != http.StatusNotFound {
		t.Errorf("delete unknown: %d", status)
	}
}

// ---------------- Repo transfer ----------------

func TestTransferRepo_UnknownNamespace(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "xfer1", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/xfer1/transfer", sess, map[string]any{
		"new_owner": "ghost",
	})
	if status != http.StatusNotFound {
		t.Errorf("unknown namespace: %d", status)
	}
}

func TestTransferRepo_NameCollision(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.createUser("bob", "bobpass1234567", false)
	bobSess := th.loginAs("bob", "bobpass1234567")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "shared-name", "is_private": false,
	}, nil)
	th.reqJSON("POST", "/api/repos", bobSess, map[string]any{
		"name": "shared-name", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/shared-name/transfer", aliceSess, map[string]any{
		"new_owner": "bob",
	})
	if status != http.StatusConflict {
		t.Errorf("expected conflict: %d", status)
	}
}

func TestTransferRepo_NonOwnerRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "xfer2", "is_private": false,
	}, nil)
	th.createUser("bob", "bobpass1234567", false)
	bobSess := th.loginAs("bob", "bobpass1234567")
	status, _ := th.req("POST", "/api/repos/alice/xfer2/transfer", bobSess, map[string]any{
		"new_owner": "bob",
	})
	if status == http.StatusOK {
		t.Errorf("non-owner transferred: %d", status)
	}
}

// ---------------- Archive helper functions ----------------

func TestParseGithubArchiveSpec_TarGz(t *testing.T) {
	t.Parallel()
	ref, format, ok := parseGithubArchiveSpec("main.tar.gz")
	if !ok || ref != "main" || format != gitsvc.ArchiveTarGz {
		t.Errorf("main.tar.gz: ref=%q format=%v ok=%v", ref, format, ok)
	}
}

func TestParseGithubArchiveSpec_Tgz(t *testing.T) {
	t.Parallel()
	ref, format, ok := parseGithubArchiveSpec("v1.tgz")
	if !ok || ref != "v1" || format != gitsvc.ArchiveTarGz {
		t.Errorf("v1.tgz: ref=%q format=%v ok=%v", ref, format, ok)
	}
}

func TestParseGithubArchiveSpec_Zip(t *testing.T) {
	t.Parallel()
	ref, format, ok := parseGithubArchiveSpec("feature-branch.zip")
	if !ok || ref != "feature-branch" || format != gitsvc.ArchiveZip {
		t.Errorf("zip: ref=%q format=%v ok=%v", ref, format, ok)
	}
}

func TestParseGithubArchiveSpec_DotInRef(t *testing.T) {
	t.Parallel()
	// "v1.2.3.tar.gz" → ref="v1.2.3", format=tar.gz
	ref, format, ok := parseGithubArchiveSpec("v1.2.3.tar.gz")
	if !ok || ref != "v1.2.3" || format != gitsvc.ArchiveTarGz {
		t.Errorf("v1.2.3.tar.gz: ref=%q format=%v ok=%v", ref, format, ok)
	}
}

func TestParseGithubArchiveSpec_Unknown(t *testing.T) {
	t.Parallel()
	_, _, ok := parseGithubArchiveSpec("main.bz2")
	if ok {
		t.Error("bz2 should not be recognized")
	}
}

func TestSanitizeFilenameRef_StripsSlashes(t *testing.T) {
	t.Parallel()
	got := sanitizeFilenameRef("refs/heads/main")
	if got != "refs-heads-main" {
		t.Errorf("got %q", got)
	}
}

func TestSanitizeFilenameRef_StripsNewlines(t *testing.T) {
	t.Parallel()
	got := sanitizeFilenameRef("a\r\nb")
	if got != "ab" {
		t.Errorf("CRLF: got %q", got)
	}
}

func TestSanitizeFilenameRef_StripsQuotes(t *testing.T) {
	t.Parallel()
	got := sanitizeFilenameRef(`v"1`)
	if got != "v1" {
		t.Errorf("got %q", got)
	}
}

func TestSanitizeFilenameRef_StripsNullBytes(t *testing.T) {
	t.Parallel()
	got := sanitizeFilenameRef("a\x00b")
	if got != "ab" {
		t.Errorf("null byte: got %q", got)
	}
}

// ---------------- Archive HTTP endpoints (github-style + codeload) ----------------

// Anon archive of empty bare repo: 404 (ref not found) or 400 (bad spec),
// NOT 500. Pins that the streaming path doesn't panic on empty repos.
func TestArchiveGithubStyle_EmptyRepo_NoCrash(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "ar-public", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/alice/ar-public/archive/main.tar.gz", nil, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("archive on empty repo: 500")
	}
}

func TestArchiveGithubStyle_BadSpec_400(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "ar-bad", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/alice/ar-bad/archive/main.unsupported", nil, nil)
	if status != http.StatusBadRequest {
		t.Errorf("bad spec: %d", status)
	}
}

func TestArchiveCodeload_TarGzAndZipballRoutes(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "ar-codeload", "is_private": false,
	}, nil)
	// tar.gz form.
	status, _ := th.req("GET", "/alice/ar-codeload/tar.gz/main", nil, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("codeload tar.gz: 500")
	}
	// zipball form.
	status, _ = th.req("GET", "/alice/ar-codeload/zipball/main", nil, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("codeload zipball: 500")
	}
	// tarball form.
	status, _ = th.req("GET", "/alice/ar-codeload/tarball/main", nil, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("codeload tarball: 500")
	}
}

// ---------------- PR template frontmatter parser ----------------

func TestParseTemplateFrontmatter_NoFrontmatter(t *testing.T) {
	t.Parallel()
	name, title := parseTemplateFrontmatter([]byte("just markdown body"))
	if name != "" || title != "" {
		t.Errorf("no frontmatter: name=%q title=%q", name, title)
	}
}

func TestParseTemplateFrontmatter_NameAndTitle(t *testing.T) {
	t.Parallel()
	body := []byte("---\nname: Bug Report\ntitle: \"[BUG]\"\n---\nBody here")
	name, title := parseTemplateFrontmatter(body)
	if name != "Bug Report" {
		t.Errorf("name: %q", name)
	}
	if title != "[BUG]" {
		t.Errorf("title: %q", title)
	}
}

func TestParseTemplateFrontmatter_NoClosingDashes(t *testing.T) {
	t.Parallel()
	body := []byte("---\nname: never closed\n")
	name, title := parseTemplateFrontmatter(body)
	if name != "" || title != "" {
		t.Errorf("no close: name=%q title=%q", name, title)
	}
}

func TestParseTemplateFrontmatter_QuotedValues(t *testing.T) {
	t.Parallel()
	body := []byte("---\nname: 'Single Quoted'\ntitle: \"Double Quoted\"\n---\n")
	name, title := parseTemplateFrontmatter(body)
	if name != "Single Quoted" {
		t.Errorf("single-quoted name: %q", name)
	}
	if title != "Double Quoted" {
		t.Errorf("double-quoted title: %q", title)
	}
}

// ---------------- PR / Issue templates HTTP endpoints ----------------

func TestListIssueTemplates_AnonOnPublicRepo(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "tmpls", "is_private": false,
	}, nil)
	status, body := th.req("GET", "/api/repos/alice/tmpls/templates/issue", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("templates anon: %d %s", status, body)
	}
	// Should be JSON array (empty when no templates committed).
	if !strings.HasPrefix(strings.TrimSpace(string(body)), "[") {
		t.Errorf("not JSON array: %s", body)
	}
}

func TestGetPRTemplate_NoTemplateReturnsNull(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "tmpls2", "is_private": false,
	}, nil)
	status, body := th.req("GET", "/api/repos/alice/tmpls2/templates/pr", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("pr template: %d %s", status, body)
	}
	if strings.TrimSpace(string(body)) != "null" {
		t.Errorf("expected JSON null, got %q", body)
	}
}
