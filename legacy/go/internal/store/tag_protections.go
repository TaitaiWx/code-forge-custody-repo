package store

import (
	"context"
	"errors"
	"regexp"
	"strings"
	"time"

	"github.com/go-git/go-git/v5/plumbing"
)

type TagCreateAccess string

const (
	TagAdministrators TagCreateAccess = "administrators"
	TagWriters        TagCreateAccess = "writers"
	TagNobody         TagCreateAccess = "nobody"
)

func (access TagCreateAccess) AllowsWriter(isAdministrator bool) bool {
	switch access {
	case "", TagWriters:
		return true
	case TagAdministrators:
		return isAdministrator
	default:
		return false
	}
}

var (
	ErrInvalidTagPattern = errors.New("pattern must be a valid tag name or a tag pattern using *")
	ErrInvalidTagAccess  = errors.New("allowed_to_create must be administrators, writers, or nobody")
)

type TagProtection struct {
	ID              int64           `json:"id"`
	Pattern         string          `json:"pattern"`
	AllowedToCreate TagCreateAccess `json:"allowed_to_create"`
	CreatedAt       time.Time       `json:"created_at"`
	matcher         *regexp.Regexp
}

func (s *Store) UpsertTagProtection(ctx context.Context, repoID int64, pattern string, access TagCreateAccess) (int64, error) {
	if err := plumbing.NewTagReferenceName(strings.ReplaceAll(pattern, "*", "x")).Validate(); pattern == "" || err != nil {
		return 0, ErrInvalidTagPattern
	}
	switch access {
	case TagAdministrators, TagWriters, TagNobody:
	default:
		return 0, ErrInvalidTagAccess
	}
	return insertID(ctx, s.db, `INSERT INTO tag_protections (repo_id, pattern, allowed_to_create, created_at)
		VALUES (?, ?, ?, ?) ON CONFLICT (repo_id, pattern) DO UPDATE SET allowed_to_create = excluded.allowed_to_create`,
		repoID, pattern, access, nowUTC())
}

func (s *Store) ListTagProtections(ctx context.Context, repoID int64) ([]TagProtection, error) {
	rows, err := s.db.QueryContext(ctx, `SELECT id, pattern, allowed_to_create, created_at
		FROM tag_protections WHERE repo_id = ? ORDER BY pattern`, repoID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []TagProtection{}
	for rows.Next() {
		var rule TagProtection
		var created string
		if err := rows.Scan(&rule.ID, &rule.Pattern, &rule.AllowedToCreate, &created); err != nil {
			return nil, err
		}
		rule.CreatedAt = parseTime(created)
		if strings.Contains(rule.Pattern, "*") {
			rule.matcher, err = regexp.Compile("^" + strings.ReplaceAll(regexp.QuoteMeta(rule.Pattern), `\*`, ".*") + "$")
			if err != nil {
				return nil, err
			}
		}
		out = append(out, rule)
	}
	return out, rows.Err()
}

func (s *Store) DeleteTagProtection(ctx context.Context, repoID, id int64) error {
	result, err := s.db.ExecContext(ctx, `DELETE FROM tag_protections WHERE id = ? AND repo_id = ?`, id, repoID)
	if err != nil {
		return err
	}
	n, err := result.RowsAffected()
	if err == nil && n == 0 {
		return ErrNotFound
	}
	return err
}

// EffectiveTagProtection returns the most restrictive matching rule. A rule
// allowing writers can never override a rule that forbids creating the tag.
func EffectiveTagProtection(rules []TagProtection, name string) TagCreateAccess {
	var access TagCreateAccess
	for _, rule := range rules {
		if rule.Pattern != name && (rule.matcher == nil || !rule.matcher.MatchString(name)) {
			continue
		}
		switch rule.AllowedToCreate {
		case TagWriters:
			if access == "" {
				access = TagWriters
			}
		case TagAdministrators:
			access = TagAdministrators
		default:
			return TagNobody
		}
	}
	return access
}

func (s *Store) TagProtectionFor(ctx context.Context, repoID int64, name string) (TagCreateAccess, error) {
	rules, err := s.ListTagProtections(ctx, repoID)
	if err != nil {
		return "", err
	}
	return EffectiveTagProtection(rules, name), nil
}
