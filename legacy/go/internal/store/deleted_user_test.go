package store

import (
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"errors"
	"testing"

	"golang.org/x/crypto/ssh"
)

// Every credential lookup used for authentication must treat a trashed user
// as nonexistent, and SoftDeleteUser revokes bearer credentials outright.
func TestSoftDeleteUser_LocksOutCredentials(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)

	pat, _, err := st.CreateToken(ctx, uid, "ci", "*")
	if err != nil {
		t.Fatal(err)
	}
	regTok, _, err := st.CreateRegistryToken(ctx, uid, "docker", "read:packages")
	if err != nil {
		t.Fatal(err)
	}
	sess, err := st.CreateSession(ctx, uid, "1.2.3.4", "ua")
	if err != nil {
		t.Fatal(err)
	}
	pub, _, _ := ed25519.GenerateKey(rand.Reader)
	sshPub, _ := ssh.NewPublicKey(pub)
	if _, err := st.AddSSHKey(ctx, uid, "laptop", string(ssh.MarshalAuthorizedKey(sshPub))); err != nil {
		t.Fatal(err)
	}
	fp := ssh.FingerprintSHA256(sshPub)
	if err := st.LinkIdentity(ctx, uid, "oidc:corp", "alice-sub", "a@x"); err != nil {
		t.Fatal(err)
	}

	if err := st.SoftDeleteUser(ctx, uid); err != nil {
		t.Fatal(err)
	}

	if u, err := st.GetUserByID(ctx, uid); err != nil || !u.Deleted {
		t.Errorf("GetUserByID: Deleted flag not set (u=%v err=%v)", u, err)
	}
	if _, err := st.GetActiveUserByID(ctx, uid); !errors.Is(err, ErrNotFound) {
		t.Errorf("GetActiveUserByID: err = %v, want ErrNotFound", err)
	}
	if _, err := st.GetSession(ctx, sess.Token); !errors.Is(err, ErrNotFound) {
		t.Errorf("GetSession: err = %v, want ErrNotFound", err)
	}
	if _, err := st.FindUserByToken(ctx, pat); !errors.Is(err, ErrNotFound) {
		t.Errorf("FindUserByToken: err = %v, want ErrNotFound", err)
	}
	if _, _, err := st.FindUserByRegistryToken(ctx, regTok); !errors.Is(err, ErrNotFound) {
		t.Errorf("FindUserByRegistryToken: err = %v, want ErrNotFound", err)
	}
	if _, _, err := st.FindUserByFingerprint(ctx, fp); !errors.Is(err, ErrNotFound) {
		t.Errorf("FindUserByFingerprint: err = %v, want ErrNotFound", err)
	}
	if _, err := st.FindUserByIdentity(ctx, "oidc:corp", "alice-sub"); !errors.Is(err, ErrNotFound) {
		t.Errorf("FindUserByIdentity: err = %v, want ErrNotFound", err)
	}
	if !st.IdentityOwnerDeleted(ctx, "oidc:corp", "alice-sub") {
		t.Error("IdentityOwnerDeleted = false for trashed owner")
	}
	for _, tbl := range []string{"sessions", "tokens", "registry_tokens"} {
		var n int
		if err := st.DB().QueryRowContext(ctx, `SELECT COUNT(*) FROM `+tbl+` WHERE user_id = ?`, uid).Scan(&n); err != nil {
			t.Fatal(err)
		}
		if n != 0 {
			t.Errorf("%s: %d rows survive soft delete, want 0", tbl, n)
		}
	}

	// Restore re-enables the long-lived identity material.
	if err := st.RestoreUser(ctx, uid); err != nil {
		t.Fatal(err)
	}
	if _, _, err := st.FindUserByFingerprint(ctx, fp); err != nil {
		t.Errorf("SSH key after restore: %v", err)
	}
	if _, err := st.FindUserByIdentity(ctx, "oidc:corp", "alice-sub"); err != nil {
		t.Errorf("identity after restore: %v", err)
	}
	if st.IdentityOwnerDeleted(ctx, "oidc:corp", "alice-sub") {
		t.Error("IdentityOwnerDeleted = true after restore")
	}
}

// RestoreUser brings back repos trashed by the user cascade, but not ones
// the user had trashed on their own before being deleted.
func TestRestoreUser_RestoresCascadedRepos(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	keep, _ := st.CreateRepo(ctx, uid, "keep", "", false)
	earlier, _ := st.CreateRepo(ctx, uid, "earlier", "", false)
	if err := st.SoftDeleteRepo(ctx, earlier); err != nil {
		t.Fatal(err)
	}
	if err := st.SoftDeleteUser(ctx, uid); err != nil {
		t.Fatal(err)
	}
	if err := st.RestoreUser(ctx, uid); err != nil {
		t.Fatal(err)
	}
	if st.IsRepoDeleted(ctx, keep) {
		t.Error("cascaded repo still in trash after RestoreUser")
	}
	if !st.IsRepoDeleted(ctx, earlier) {
		t.Error("repo trashed before the user delete was restored too")
	}
}
