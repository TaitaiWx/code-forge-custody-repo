package store

import "testing"

func TestServiceCatalogFiltersBeforePaging(t *testing.T) {
	st := newTestStore(t)
	ctx := t.Context()
	createUser := func(name string) int64 {
		t.Helper()
		id, err := st.CreateUser(ctx, name, name+"@example.test", "fixture-password", false)
		if err != nil {
			t.Fatal(err)
		}
		return id
	}
	owner := createUser("catalogowner")
	viewer := createUser("catalogviewer")
	org, err := st.CreateOrg(ctx, "catalog-team", "", owner)
	if err != nil {
		t.Fatal(err)
	}
	createRepo := func(name string, private bool) int64 {
		t.Helper()
		id, err := st.CreateRepoInOrg(ctx, owner, org.ID, name, "", private)
		if err != nil {
			t.Fatal(err)
		}
		if err := st.SetServiceCatalogRegistration(ctx, id, true); err != nil {
			t.Fatal(err)
		}
		return id
	}
	private := createRepo("private-service", true)
	public := createRepo("public-service", false)
	assertPage := func(namespace string, after int64, want int64) {
		t.Helper()
		repos, err := st.ListServiceCatalogRepos(ctx, viewer, false, namespace, after, 1)
		if err != nil {
			t.Fatal(err)
		}
		if want == 0 && len(repos) == 0 {
			return
		}
		if len(repos) != 1 || repos[0].ID != want {
			t.Fatalf("page after %d contains %d repositories, expected %d", after, len(repos), want)
		}
	}
	assertPage("", 0, public)
	assertPage("another-team", 0, 0)
	if err := st.AddOrgMember(ctx, org.ID, viewer, OrgRoleMember); err != nil {
		t.Fatal(err)
	}
	assertPage(org.Name, 0, private)
	assertPage(org.Name, private, public)
	if err := st.RemoveOrgMember(ctx, org.ID, viewer); err != nil {
		t.Fatal(err)
	}
	assertPage(org.Name, 0, public)
	if err := st.SoftDeleteRepo(ctx, public); err != nil {
		t.Fatal(err)
	}
	assertPage(org.Name, 0, 0)
}
