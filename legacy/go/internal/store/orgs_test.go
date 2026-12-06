package store

import (
	"context"
	"testing"
)

func TestOrgCreateAndMembership(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	alice, _ := st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)
	bob, _ := st.CreateUser(ctx, "bob", "b@x.com", "password1234", false)

	o, err := st.CreateOrg(ctx, "acme", "ACME Corp", alice)
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if o.Name != "acme" {
		t.Errorf("name: %q", o.Name)
	}
	// Creator is auto-owner.
	if role := st.OrgRoleOf(ctx, o.ID, alice); role != OrgRoleOwner {
		t.Errorf("creator should be owner, got %q", role)
	}

	// Add bob as member.
	if err := st.AddOrgMember(ctx, o.ID, bob, OrgRoleMember); err != nil {
		t.Fatal(err)
	}
	members, _ := st.ListOrgMembers(ctx, o.ID)
	if len(members) != 2 {
		t.Errorf("want 2 members, got %d", len(members))
	}
	// Bob's orgs.
	mine, _ := st.ListOrgsForUser(ctx, bob)
	if len(mine) != 1 || mine[0].Name != "acme" {
		t.Errorf("bob's orgs: %+v", mine)
	}
	// Promote bob.
	if err := st.AddOrgMember(ctx, o.ID, bob, OrgRoleAdmin); err != nil {
		t.Fatal(err)
	}
	if role := st.OrgRoleOf(ctx, o.ID, bob); role != OrgRoleAdmin {
		t.Errorf("after promote: %q", role)
	}
}

func TestOrgNameCollidesWithUser(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)
	if _, err := st.CreateOrg(ctx, "alice", "should fail", uid); err == nil {
		t.Error("creating org with username should fail")
	}
}

func TestNamespaceLookup(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)
	o, _ := st.CreateOrg(ctx, "acme", "", uid)
	{
		u, oid, kind := st.NamespaceLookup(ctx, "alice")
		if u != uid || oid != 0 || kind != "user" {
			t.Errorf("alice lookup: u=%d oid=%d kind=%s", u, oid, kind)
		}
	}
	{
		u, oid, kind := st.NamespaceLookup(ctx, "acme")
		if u != 0 || oid != o.ID || kind != "org" {
			t.Errorf("acme lookup: u=%d oid=%d kind=%s", u, oid, kind)
		}
	}
	{
		u, oid, kind := st.NamespaceLookup(ctx, "ghost")
		if u != 0 || oid != 0 || kind != "" {
			t.Errorf("ghost lookup: u=%d oid=%d kind=%s", u, oid, kind)
		}
	}
}

func TestOrgRepoCreateAndPermissions(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	alice, _ := st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)
	bob, _ := st.CreateUser(ctx, "bob", "b@x.com", "password1234", false)
	stranger, _ := st.CreateUser(ctx, "stranger", "s@x.com", "password1234", false)

	o, _ := st.CreateOrg(ctx, "acme", "", alice)
	_ = st.AddOrgMember(ctx, o.ID, bob, OrgRoleMember)

	repoID, err := st.CreateRepoInOrg(ctx, alice, o.ID, "tools", "", true) // private
	if err != nil {
		t.Fatal(err)
	}
	repo, err := st.GetRepoByID(ctx, repoID)
	if err != nil {
		t.Fatal(err)
	}
	// OwnerUsername is the namespace = "acme"
	if repo.OwnerUsername != "acme" {
		t.Errorf("namespace: want acme got %q", repo.OwnerUsername)
	}
	if repo.OrgID == nil || *repo.OrgID != o.ID {
		t.Errorf("org_id: %+v", repo.OrgID)
	}

	// Lookup by namespace+name.
	r2, err := st.GetRepo(ctx, "acme", "tools")
	if err != nil {
		t.Fatalf("get acme/tools: %v", err)
	}
	if r2.ID != repoID {
		t.Errorf("got wrong repo: %d vs %d", r2.ID, repoID)
	}

	// Permissions:
	if !st.CanRead(ctx, repo, alice, false) {
		t.Error("alice (creator) should read")
	}
	if !st.CanRead(ctx, repo, bob, false) {
		t.Error("bob (member) should read private org repo")
	}
	if st.CanRead(ctx, repo, stranger, false) {
		t.Error("stranger should NOT read private org repo")
	}
	if !st.CanWrite(ctx, repo, bob, false) {
		t.Error("bob (member) should write to org repo")
	}
}

func TestRepoTransfer(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	alice, _ := st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)
	bob, _ := st.CreateUser(ctx, "bob", "b@x.com", "password1234", false)
	o, _ := st.CreateOrg(ctx, "acme", "", alice)

	rid, _ := st.CreateRepo(ctx, alice, "moveme", "", false)
	// Transfer to org acme.
	if err := st.TransferRepo(ctx, rid, alice, &o.ID); err != nil {
		t.Fatal(err)
	}
	r, _ := st.GetRepoByID(ctx, rid)
	if r.OwnerUsername != "acme" {
		t.Errorf("after transfer: namespace = %q", r.OwnerUsername)
	}

	// Transfer to bob (user namespace).
	if err := st.TransferRepo(ctx, rid, bob, nil); err != nil {
		t.Fatal(err)
	}
	r, _ = st.GetRepoByID(ctx, rid)
	if r.OwnerUsername != "bob" {
		t.Errorf("after transfer to bob: %q", r.OwnerUsername)
	}
	if r.OrgID != nil {
		t.Errorf("org_id should be nil after user transfer: %+v", r.OrgID)
	}
}

func TestSavedReplies(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)
	if _, err := st.CreateSavedReply(ctx, uid, "lgtm", "Looks good to me!"); err != nil {
		t.Fatal(err)
	}
	if _, err := st.CreateSavedReply(ctx, uid, "thanks", "Thanks for the contribution."); err != nil {
		t.Fatal(err)
	}
	list, _ := st.ListSavedReplies(ctx, uid)
	if len(list) != 2 {
		t.Errorf("want 2 replies, got %d", len(list))
	}
	// Duplicate title should fail (UNIQUE constraint).
	if _, err := st.CreateSavedReply(ctx, uid, "lgtm", "different body"); err == nil {
		t.Error("duplicate title should fail")
	}
}

func TestBodyReactions(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	alice, _ := st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)
	rid, _ := st.CreateRepo(ctx, alice, "r", "", false)
	pr, _ := st.CreatePR(ctx, rid, alice, "first", "body", "feat", "main")
	if _, err := st.AddReaction(ctx, ReactionPRBody, pr.ID, alice, "+1"); err != nil {
		t.Fatal(err)
	}
	summaries, _ := st.ListReactions(ctx, ReactionPRBody, pr.ID, alice)
	if len(summaries) != 1 || summaries[0].Emoji != "+1" || summaries[0].Count != 1 {
		t.Errorf("body reaction: %+v", summaries)
	}
}
