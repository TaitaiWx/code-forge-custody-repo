package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"time"
)

type Release struct {
	ID           int64
	RepoID       int64
	Tag          string
	Name         string
	Body         string
	IsDraft      bool
	IsPrerelease bool
	AuthorID     int64
	AuthorName   string
	CreatedAt    time.Time
	UpdatedAt    time.Time
}

type ReleaseAsset struct {
	ID            int64
	ReleaseID     int64
	Name          string
	SizeBytes     int64
	ContentType   string
	StoragePath   string
	DownloadCount int64
	CreatedAt     time.Time
}

func (s *Store) CreateRelease(ctx context.Context, repoID, authorID int64, tag, name, body string, isDraft, isPre bool) (*Release, error) {
	if tag == "" {
		return nil, fmt.Errorf("tag required")
	}
	if name == "" {
		name = tag
	}
	now := nowUTC()
	res, err := s.db.ExecContext(ctx,
		`INSERT INTO releases (repo_id, tag, name, body, is_draft, is_prerelease, author_id, created_at, updated_at)
		 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`,
		repoID, tag, name, body, boolToInt(isDraft), boolToInt(isPre), authorID, now, now)
	if err != nil {
		return nil, err
	}
	id, _ := res.LastInsertId()
	return s.GetReleaseByID(ctx, id)
}

func (s *Store) UpdateRelease(ctx context.Context, id int64, name, body string, isDraft, isPre bool) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE releases SET name = ?, body = ?, is_draft = ?, is_prerelease = ?, updated_at = ? WHERE id = ?`,
		name, body, boolToInt(isDraft), boolToInt(isPre), nowUTC(), id)
	return err
}

func (s *Store) DeleteRelease(ctx context.Context, repoID, id int64) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM releases WHERE id = ? AND repo_id = ?`, id, repoID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) GetReleaseByID(ctx context.Context, id int64) (*Release, error) {
	return s.scanRelease(ctx, `WHERE r.id = ?`, id)
}

func (s *Store) GetReleaseByTag(ctx context.Context, repoID int64, tag string) (*Release, error) {
	return s.scanRelease(ctx, `WHERE r.repo_id = ? AND r.tag = ?`, repoID, tag)
}

func (s *Store) ListReleases(ctx context.Context, repoID int64) ([]*Release, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT r.id, r.repo_id, r.tag, r.name, r.body, r.is_draft, r.is_prerelease,
		       r.author_id, u.username, r.created_at, r.updated_at
		FROM releases r JOIN users u ON u.id = r.author_id
		WHERE r.repo_id = ?
		ORDER BY r.created_at DESC`, repoID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*Release
	for rows.Next() {
		r, err := scanReleaseRow(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

func (s *Store) AddReleaseAsset(ctx context.Context, releaseID int64, name, contentType, storagePath string, size int64) (int64, error) {
	res, err := s.db.ExecContext(ctx,
		`INSERT INTO release_assets (release_id, name, size_bytes, content_type, storage_path, created_at)
		 VALUES (?, ?, ?, ?, ?, ?)`,
		releaseID, name, size, contentType, storagePath, nowUTC())
	if err != nil {
		return 0, err
	}
	return res.LastInsertId()
}

func (s *Store) ListReleaseAssets(ctx context.Context, releaseID int64) ([]*ReleaseAsset, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, release_id, name, size_bytes, content_type, storage_path, download_count, created_at
		 FROM release_assets WHERE release_id = ? ORDER BY name`, releaseID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*ReleaseAsset
	for rows.Next() {
		var a ReleaseAsset
		var created string
		if err := rows.Scan(&a.ID, &a.ReleaseID, &a.Name, &a.SizeBytes, &a.ContentType, &a.StoragePath, &a.DownloadCount, &created); err != nil {
			return nil, err
		}
		a.CreatedAt = parseTime(created)
		out = append(out, &a)
	}
	return out, rows.Err()
}

func (s *Store) GetReleaseAsset(ctx context.Context, id int64) (*ReleaseAsset, error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT id, release_id, name, size_bytes, content_type, storage_path, download_count, created_at
		 FROM release_assets WHERE id = ?`, id)
	var a ReleaseAsset
	var created string
	err := row.Scan(&a.ID, &a.ReleaseID, &a.Name, &a.SizeBytes, &a.ContentType, &a.StoragePath, &a.DownloadCount, &created)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	a.CreatedAt = parseTime(created)
	return &a, nil
}

func (s *Store) IncrementAssetDownload(ctx context.Context, id int64) {
	_, _ = s.db.ExecContext(ctx, `UPDATE release_assets SET download_count = download_count + 1 WHERE id = ?`, id)
}

// --- internal ---

func (s *Store) scanRelease(ctx context.Context, where string, args ...any) (*Release, error) {
	row := s.db.QueryRowContext(ctx, `
		SELECT r.id, r.repo_id, r.tag, r.name, r.body, r.is_draft, r.is_prerelease,
		       r.author_id, u.username, r.created_at, r.updated_at
		FROM releases r JOIN users u ON u.id = r.author_id `+where, args...)
	r, err := scanReleaseRow(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	return r, err
}

func scanReleaseRow(rs rowScanner) (*Release, error) {
	var r Release
	var draft, pre int
	var created, updated string
	if err := rs.Scan(&r.ID, &r.RepoID, &r.Tag, &r.Name, &r.Body, &draft, &pre,
		&r.AuthorID, &r.AuthorName, &created, &updated); err != nil {
		return nil, err
	}
	r.IsDraft = draft != 0
	r.IsPrerelease = pre != 0
	r.CreatedAt = parseTime(created)
	r.UpdatedAt = parseTime(updated)
	return &r, nil
}
