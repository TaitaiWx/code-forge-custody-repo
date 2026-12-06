package store

import (
	"context"
	"errors"
)

var ErrPackagePermission = errors.New("package write access required")

func (s *Store) CanReadPackage(ctx context.Context, pkg *Package, userID int64, isAdmin bool) bool {
	if pkg.Visibility == "public" || isAdmin {
		return true
	}
	if userID == 0 {
		return false
	}
	if pkg.OrgID != nil {
		return s.EffectiveOrgRole(ctx, *pkg.OrgID, userID) != ""
	}
	return pkg.OwnerID == userID
}

func (s *Store) CanWritePackage(ctx context.Context, pkg *Package, userID int64, isAdmin bool) bool {
	if isAdmin {
		return true
	}
	if userID == 0 {
		return false
	}
	if pkg.OrgID != nil {
		role := s.EffectiveOrgRole(ctx, *pkg.OrgID, userID)
		return role == OrgRoleOwner || role == OrgRoleAdmin
	}
	return pkg.OwnerID == userID
}

// PublishPackage opens an existing package for writing or creates one in a
// current user or organization namespace. An existing package keeps its owner.
func (s *Store) PublishPackage(ctx context.Context, actor *User, owner, registry, scope, name string) (*Package, error) {
	pkg, err := s.GetPackage(ctx, owner, registry, scope, name)
	if errors.Is(err, ErrNotFound) {
		pkg, err = s.resolvePackageOwner(ctx, owner)
	}
	if err != nil {
		return nil, err
	}
	if !s.CanWritePackage(ctx, pkg, actor.ID, actor.IsAdmin) {
		return nil, ErrPackagePermission
	}
	if pkg.OrgID != nil {
		return s.upsertPackage(ctx, nil, pkg.OrgID, pkg.OwnerLogin, registry, scope, name)
	}
	return s.UpsertPackage(ctx, pkg.OwnerID, pkg.OwnerLogin, registry, scope, name)
}

func (s *Store) resolvePackageOwner(ctx context.Context, owner string) (*Package, error) {
	org, err := s.GetOrgByName(ctx, owner)
	if err == nil {
		return &Package{OrgID: &org.ID, OwnerLogin: org.Name}, nil
	}
	if !errors.Is(err, ErrNotFound) {
		return nil, err
	}
	user, err := s.GetUserByUsername(ctx, owner)
	if err != nil {
		return nil, err
	}
	if user.Deleted {
		return nil, ErrNotFound
	}
	return &Package{OwnerID: user.ID, OwnerLogin: user.Username}, nil
}
