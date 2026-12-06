package store

import "context"

// IsWikiPathClaimed includes repositories in the trash. Older databases can
// contain an ordinary repository with a slug that ends in .wiki.
func (s *Store) IsWikiPathClaimed(ctx context.Context, namespace, name string) (bool, error) {
	return s.isWikiPathClaimed(ctx, s.db, namespace, name)
}

func (s *Store) isWikiPathClaimed(ctx context.Context, q queryRower, namespace, name string) (bool, error) {
	var claimed bool
	err := q.QueryRowContext(ctx, `SELECT EXISTS (
		SELECT 1 FROM repos r JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		WHERE `+repoNameSQL(`CAST(COALESCE(o.name, u.username) AS TEXT)`, s.isPostgres())+` = `+repoNameSQL(`CAST(? AS TEXT)`, s.isPostgres())+`
		AND `+repoNameSQL(`r.name`, s.isPostgres())+` = `+repoNameSQL(`CAST(? AS TEXT)`, s.isPostgres())+`
	)`, namespace, name+".wiki").Scan(&claimed)
	return claimed, err
}
