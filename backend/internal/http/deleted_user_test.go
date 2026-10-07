package http

import (
	"context"
	"net/http"
	"path/filepath"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/oidc"
)

// bearerStatus issues GET path with an Authorization: Bearer header.
func (h *testHarness) bearerStatus(path, token string) int {
	h.t.Helper()
	req, err := http.NewRequest("GET", h.srv.URL+path, nil)
	if err != nil {
		h.t.Fatal(err)
	}
	req.Header.Set("Authorization", "Bearer "+token)
	resp, err := (&http.Client{Timeout: 10 * time.Second}).Do(req)
	if err != nil {
		h.t.Fatal(err)
	}
	resp.Body.Close()
	return resp.StatusCode
}

// A soft-deleted user must be locked out of every HTTP auth path: password
// login, an existing session cookie, a bearer PAT (REST + MCP share the
// LoadUser middleware), and git smart-HTTP Basic with password or PAT.
//
// Two variants: via SoftDeleteUser (which also revokes sessions/tokens),
// and via a bare deleted_at stamp with credentials still on file — the
// state of instances trashed before revocation existed, which the lookup
// filters alone must cover.
func TestDeletedUser_LockedOutOfHTTP(t *testing.T) {
	t.Parallel()
	for _, mode := range []string{"SoftDeleteUser", "deleted_at only"} {
		t.Run(mode, func(t *testing.T) {
			th := newTestHarness(t)
			ctx := context.Background()
			th.createUser("alice", "alicepass1234", false)
			bobID := th.createUser("bob", "bobpass12345", false)
			aliceSess := th.loginAs("alice", "alicepass1234")
			th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{"name": "secret", "is_private": true}, nil)
			seedRealRepo(t, filepath.Join(th.h.DataDir, "repos"), "alice", "secret")
			repo, err := th.store.GetRepo(ctx, "alice", "secret")
			if err != nil {
				t.Fatal(err)
			}
			if err := th.store.AddCollaborator(ctx, repo.ID, bobID, "write"); err != nil {
				t.Fatal(err)
			}
			pat, _, err := th.store.CreateToken(ctx, bobID, "cli", "*")
			if err != nil {
				t.Fatal(err)
			}
			bobSess := th.loginAs("bob", "bobpass12345")
			const refs = "/alice/secret.git/info/refs?service=git-upload-pack"

			// Sanity: every path works while bob is live.
			if st, _ := th.req("GET", "/api/auth/me", bobSess, nil); st != http.StatusOK {
				t.Fatalf("live session /auth/me = %d", st)
			}
			if st := th.bearerStatus("/api/auth/me", pat); st != http.StatusOK {
				t.Fatalf("live PAT /auth/me = %d", st)
			}
			if st := th.rawReq("GET", refs, "bob", "bobpass12345", "", nil); st != http.StatusOK {
				t.Fatalf("live git basic password = %d", st)
			}
			if st := th.rawReq("GET", refs, "bob", pat, "", nil); st != http.StatusOK {
				t.Fatalf("live git basic PAT = %d", st)
			}

			if mode == "SoftDeleteUser" {
				err = th.store.SoftDeleteUser(ctx, bobID)
			} else {
				_, err = th.store.DB().ExecContext(ctx, `UPDATE users SET deleted_at = ? WHERE id = ?`,
					time.Now().UTC().Format(time.RFC3339Nano), bobID)
			}
			if err != nil {
				t.Fatal(err)
			}

			if st, _ := th.req("POST", "/api/auth/login", nil, map[string]string{
				"username": "bob", "password": "bobpass12345",
			}); st == http.StatusOK {
				t.Error("password login succeeded for deleted user")
			}
			if st, _ := th.req("GET", "/api/auth/me", bobSess, nil); st == http.StatusOK {
				t.Error("existing session cookie still valid for deleted user")
			}
			if st := th.bearerStatus("/api/auth/me", pat); st == http.StatusOK {
				t.Error("bearer PAT still valid for deleted user")
			}
			if st := th.rawReq("GET", refs, "bob", "bobpass12345", "", nil); st == http.StatusOK {
				t.Error("git HTTP basic (password) still works for deleted user")
			}
			if st := th.rawReq("GET", refs, "bob", pat, "", nil); st == http.StatusOK {
				t.Error("git HTTP basic (PAT) still works for deleted user")
			}
			// Alice is unaffected.
			if st := th.rawReq("GET", refs, "alice", "alicepass1234", "", nil); st != http.StatusOK {
				t.Errorf("other user's git access broke: %d", st)
			}
		})
	}
}

// OIDC login into a trashed account (linked identity) is refused with 403
// and does not provision a replacement user.
func TestDeletedUser_OIDCLoginRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithOIDC(t)
	ctx := context.Background()
	uid := th.createUser("alice", "alicepass1234", false)
	if err := th.store.LinkIdentity(ctx, uid, "oidc:mockidp", "alice-sub", "alice@test.local"); err != nil {
		t.Fatal(err)
	}
	th.oidcMock.SetUser(oidc.Userinfo{
		Sub: "alice-sub", Email: "alice@test.local", EmailVerified: true, PreferredUsername: "alice",
	})
	if err := th.store.SoftDeleteUser(ctx, uid); err != nil {
		t.Fatal(err)
	}
	if status, body := driveOIDCLogin(t, th); status != http.StatusForbidden {
		t.Fatalf("OIDC login for deleted user: status = %d, want 403; body=%s", status, body)
	}
	if n, _ := th.store.CountUsers(ctx); n != 1 {
		t.Errorf("user count = %d, want 1", n)
	}
	// After restore the same IdP login works again.
	if err := th.store.RestoreUser(ctx, uid); err != nil {
		t.Fatal(err)
	}
	if status, body := driveOIDCLogin(t, th); status != http.StatusFound {
		t.Fatalf("OIDC login after restore: status = %d, want 302; body=%s", status, body)
	}
}
