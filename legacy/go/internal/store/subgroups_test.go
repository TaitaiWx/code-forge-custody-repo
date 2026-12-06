package store

import (
	"context"
	"testing"
)

func TestCreateSubgroup_AppendsToParentPath(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)

	parent, err := st.CreateOrg(ctx, "novel-isr", "", uid)
	if err != nil {
		t.Fatalf("CreateOrg: %v", err)
	}
	if parent.Path != "novel-isr" {
		t.Errorf("top-level org path = %q, want novel-isr", parent.Path)
	}

	front, err := st.CreateSubgroup(ctx, parent.ID, "front", "frontend group", uid)
	if err != nil {
		t.Fatalf("CreateSubgroup: %v", err)
	}
	if front.Path != "novel-isr/front" {
		t.Errorf("subgroup path = %q, want novel-isr/front", front.Path)
	}
	if front.ParentID == nil || *front.ParentID != parent.ID {
		t.Errorf("subgroup parent_id mismatch: %+v", front.ParentID)
	}
}

func TestCreateSubgroup_RejectsBadNames(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	parent, _ := st.CreateOrg(ctx, "novel-isr", "", uid)

	if _, err := st.CreateSubgroup(ctx, parent.ID, "with/slash", "", uid); err == nil {
		t.Error("slash in name should error")
	}
	if _, err := st.CreateSubgroup(ctx, parent.ID, "with space", "", uid); err == nil {
		t.Error("space in name should error")
	}
}

func TestResolveOrgByPath(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	parent, _ := st.CreateOrg(ctx, "novel-isr", "", uid)
	front, _ := st.CreateSubgroup(ctx, parent.ID, "front", "", uid)

	got, err := st.ResolveOrgByPath(ctx, "novel-isr/front")
	if err != nil {
		t.Fatalf("ResolveOrgByPath: %v", err)
	}
	if got == nil || got.ID != front.ID {
		t.Errorf("ResolveOrgByPath returned wrong row: %+v", got)
	}

	miss, err := st.ResolveOrgByPath(ctx, "nope/nope")
	if err != nil {
		t.Errorf("expected nil error on miss, got %v", err)
	}
	if miss != nil {
		t.Errorf("expected nil org on miss, got %+v", miss)
	}
}

func TestListSubgroups(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	parent, _ := st.CreateOrg(ctx, "novel-isr", "", uid)
	_, _ = st.CreateSubgroup(ctx, parent.ID, "front", "", uid)
	_, _ = st.CreateSubgroup(ctx, parent.ID, "backend", "", uid)

	subs, err := st.ListSubgroups(ctx, parent.ID)
	if err != nil {
		t.Fatalf("ListSubgroups: %v", err)
	}
	if len(subs) != 2 {
		t.Errorf("expected 2 subgroups, got %d", len(subs))
	}
}

func TestEffectiveOrgRole_InheritsFromParent(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)
	other, _ := st.CreateUser(ctx, "bob", "b@x.com", "password1234", false)

	parent, _ := st.CreateOrg(ctx, "novel-isr", "", uid)
	// Bob is admin of the parent.
	_ = st.AddOrgMember(ctx, parent.ID, other, "admin")

	// Subgroup directly under parent. Bob should inherit admin.
	front, _ := st.CreateSubgroup(ctx, parent.ID, "front", "", uid)
	if role := st.EffectiveOrgRole(ctx, front.ID, other); role != "admin" {
		t.Errorf("Bob effective role on front = %q, want admin (inherited)", role)
	}

	// Grandchild — same inheritance.
	ui, _ := st.CreateSubgroup(ctx, front.ID, "ui", "", uid)
	if role := st.EffectiveOrgRole(ctx, ui.ID, other); role != "admin" {
		t.Errorf("Bob effective role on ui = %q, want admin (transitive)", role)
	}

	// A user with no membership anywhere → empty string.
	stranger, _ := st.CreateUser(ctx, "carol", "c@x.com", "password1234", false)
	if role := st.EffectiveOrgRole(ctx, ui.ID, stranger); role != "" {
		t.Errorf("stranger effective role = %q, want empty", role)
	}
}

func TestFormatOrgPath(t *testing.T) {
	t.Parallel()
	cases := []struct {
		in   []string
		want string
	}{
		{[]string{"novel-isr"}, "novel-isr"},
		{[]string{"novel-isr", "front"}, "novel-isr/front"},
		{[]string{"/novel-isr/", "/front/"}, "novel-isr/front"},
		{[]string{"a", "", "b"}, "a/b"},
		{[]string{}, ""},
	}
	for _, c := range cases {
		if got := FormatOrgPath(c.in...); got != c.want {
			t.Errorf("FormatOrgPath(%v) = %q, want %q", c.in, got, c.want)
		}
	}
}
