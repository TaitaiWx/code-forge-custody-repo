package store

import "context"

func (s *Store) ServiceCatalogRegistered(ctx context.Context, repoID int64) (bool, error) {
	var registered bool
	err := s.db.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM service_catalog_repositories WHERE repo_id = ?)`, repoID).Scan(&registered)
	return registered, err
}

func (s *Store) SetServiceCatalogRegistration(ctx context.Context, repoID int64, registered bool) error {
	if registered {
		_, err := s.db.ExecContext(ctx, `INSERT INTO service_catalog_repositories (repo_id) VALUES (?) ON CONFLICT (repo_id) DO NOTHING`, repoID)
		return err
	}
	_, err := s.db.ExecContext(ctx, `DELETE FROM service_catalog_repositories WHERE repo_id = ?`, repoID)
	return err
}

// ListServiceCatalogRepos uses the same visibility rules as CanRead. Apply
// them before the page limit so unauthorized rows cannot affect the cursor.
func (s *Store) ListServiceCatalogRepos(ctx context.Context, viewerID int64, viewerIsAdmin bool, namespace string, afterID int64, limit int) ([]*Repo, error) {
	args := append([]any{afterID, namespace, namespace}, repoViewerArgs(viewerID, viewerIsAdmin)...)
	args = append(args, limit)
	rows, err := s.db.QueryContext(ctx, `
		SELECT r.id, r.owner_id, COALESCE(o.name, u.username), r.org_id, r.name, r.description,
		       r.is_private, r.is_archived, r.wiki_enabled, r.parent_id, r.default_branch, r.created_at, r.updated_at
		FROM service_catalog_repositories c
		JOIN repos r ON r.id = c.repo_id
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		WHERE c.repo_id > ? AND r.deleted_at = ''
		  AND (? = '' OR COALESCE(o.name, u.username) = ?)
		  AND `+readableRepo+`
		ORDER BY c.repo_id LIMIT ?`, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var repos []*Repo
	for rows.Next() {
		repo, err := scanRepo(rows)
		if err != nil {
			return nil, err
		}
		repos = append(repos, repo)
	}
	return repos, rows.Err()
}
