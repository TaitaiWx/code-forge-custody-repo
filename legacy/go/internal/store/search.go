package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"strings"
	"time"
	"unicode"
)

// normalizeFTSQuery sanitizes user input for SQLite FTS5 MATCH. FTS5 has its
// own grammar (`AND`, `OR`, parentheses, `:`, quotes...); raw user input often
// produces "fts5: syntax error near ..." that surfaces as 500s. We:
//   - trim whitespace
//   - split on whitespace
//   - wrap each token in double-quotes (FTS5 quotes literals; internal quotes
//     are escaped by doubling, per the FTS5 docs)
//   - append `*` for prefix matching, so typing "fo" finds "foo"
//   - empty input collapses to "*" so the query still parses (matches all)
func normalizeFTSQuery(s string) string {
	s = strings.TrimSpace(s)
	if s == "" {
		return "*"
	}
	tokens := strings.Fields(s)
	parts := make([]string, 0, len(tokens))
	for _, tok := range tokens {
		tok = strings.ReplaceAll(tok, `"`, `""`)
		parts = append(parts, `"`+tok+`"*`)
	}
	return strings.Join(parts, " ")
}

// pgTSQuery is the Postgres counterpart of normalizeFTSQuery: it turns free
// user input into a to_tsquery('simple', ...) expression with prefix matching
// on every token, joined by op ("&" for all-terms, "|" for any-term). Input is
// split on anything that is not a letter or digit, so tsquery operators and
// quotes in user input can never reach the parser. Returns "" when no
// searchable token remains; callers treat that as "no hits".
func pgTSQuery(s, op string) string {
	tokens := strings.FieldsFunc(s, func(r rune) bool {
		return !unicode.IsLetter(r) && !unicode.IsDigit(r) && r != '_'
	})
	parts := make([]string, 0, len(tokens))
	for _, tok := range tokens {
		parts = append(parts, "'"+tok+"':*")
	}
	return strings.Join(parts, " "+op+" ")
}

// SearchHit is one result from SearchFiles / SearchFilesInRepo. It carries
// enough context (owner + repo + path + branch) for the caller to render a
// link, plus content for previewing or feeding to an AI prompt.
//
// Snippet vs Body:
//   - Global search (SearchFiles) populates `Snippet`: a short FTS5-extracted
//     ~12-word excerpt with `<<…>>` highlights, suitable for a results list.
//   - In-repo search (SearchFilesInRepo) populates `Body`: the file content
//     truncated to maxBytesPerHit, suitable for prompt construction.
type SearchHit struct {
	RepoID  int64  `json:"repo_id"`
	Owner   string `json:"owner"`
	Repo    string `json:"repo"`
	Ref     string `json:"ref"`
	Path    string `json:"path"`
	Snippet string `json:"snippet,omitempty"`
	Body    string `json:"body,omitempty"`
}

// IndexFile upserts one file's content into the FTS5 index. Re-index of the
// same (repo, ref, path) replaces the previous row.
func (s *Store) IndexFile(ctx context.Context, repoID int64, ref, path, content string) error {
	if _, err := s.db.ExecContext(ctx,
		`DELETE FROM file_index WHERE repo_id = ? AND ref = ? AND path = ?`,
		repoID, ref, path); err != nil {
		return err
	}
	_, err := s.db.ExecContext(ctx,
		`INSERT INTO file_index (repo_id, ref, path, content) VALUES (?, ?, ?, ?)`,
		repoID, ref, path, content)
	return err
}

// PurgeIndex drops every indexed file for one (repo, branch). Called before a
// re-index so that deleted/renamed files don't linger as ghost search hits.
func (s *Store) PurgeIndex(ctx context.Context, repoID int64, ref string) error {
	_, err := s.db.ExecContext(ctx,
		`DELETE FROM file_index WHERE repo_id = ? AND ref = ?`, repoID, ref)
	return err
}

type IndexedFile struct {
	Path    string
	Content string
}

type RepositoryIndexSnapshot struct {
	Files        []IndexedFile
	Contributors []Contributor
	LicenseSPDX  string
	LicensePath  string
}

// ReplaceRepositoryIndex publishes a staged snapshot while the caller holds
// the shared-volume index lock. The previous snapshot remains readable until
// commit. A ref change during publication rolls the entire replacement back.
func (s *Store) ReplaceRepositoryIndex(ctx context.Context, repoID int64, branch string, snapshot RepositoryIndexSnapshot, stillCurrent func() (bool, error)) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if err := s.lockAccountLifecycleShared(ctx, tx); err != nil {
		return err
	}
	updated, err := tx.ExecContext(ctx, `UPDATE repos SET license_spdx = ?, license_path = ?
		WHERE id = ? AND default_branch = ? AND deleted_at = ''`, snapshot.LicenseSPDX, snapshot.LicensePath, repoID, branch)
	if err != nil {
		return err
	}
	if rows, err := updated.RowsAffected(); err != nil || rows == 0 {
		return err
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM file_index WHERE repo_id = ? AND ref = ?`, repoID, branch); err != nil {
		return err
	}
	for len(snapshot.Files) > 0 {
		count, bytes := 0, 0
		args := make([]any, 0, 64*4)
		for count < len(snapshot.Files) && count < 64 && bytes < 2*1024*1024 {
			file := snapshot.Files[count]
			args = append(args, repoID, branch, file.Path, file.Content)
			bytes += len(file.Path) + len(file.Content)
			count++
		}
		values := strings.Repeat("(?, ?, ?, ?), ", count-1) + "(?, ?, ?, ?)"
		if _, err := tx.ExecContext(ctx, `INSERT INTO file_index (repo_id, ref, path, content) VALUES `+values, args...); err != nil {
			return err
		}
		snapshot.Files = snapshot.Files[count:]
	}
	if err := s.replaceIndexContributors(ctx, tx, repoID, snapshot.Contributors); err != nil {
		return err
	}
	if current, err := stillCurrent(); err != nil || !current {
		return err
	}
	return tx.Commit()
}

func (s *Store) replaceIndexContributors(ctx context.Context, tx *sql.Tx, repoID int64, contributors []Contributor) error {
	if _, err := tx.ExecContext(ctx, `DELETE FROM repo_contributors WHERE repo_id = ?`, repoID); err != nil {
		return err
	}
	email := "staged.email"
	if s.isPostgres() {
		email = "CAST(staged.email AS citext)"
	}
	for start := 0; start < len(contributors); start += 128 {
		batch := contributors[start:min(start+128, len(contributors))]
		args := make([]any, 0, len(batch)*4+1)
		for _, contributor := range batch {
			args = append(args, contributor.Email, contributor.Name, contributor.Commits, contributor.LastSeen.UTC().Format(time.RFC3339))
		}
		args = append(args, repoID)
		const row = "(CAST(? AS TEXT), CAST(? AS TEXT), CAST(? AS BIGINT), CAST(? AS TEXT))"
		values := strings.Repeat(row+", ", len(batch)-1) + row
		if _, err := tx.ExecContext(ctx, `WITH staged(email, name, commits, last_seen) AS (VALUES `+values+`)
			INSERT INTO repo_contributors (repo_id, email, name, user_id, commits, last_seen)
			SELECT CAST(? AS BIGINT), staged.email, staged.name, users.id, staged.commits, staged.last_seen
			FROM staged LEFT JOIN users ON users.email = `+email, args...); err != nil {
			return err
		}
	}
	return nil
}

// SearchFiles runs a global code search across every repo the caller can read.
// Visibility follows CanRead and is applied before ranking is limited.
func (s *Store) SearchFiles(ctx context.Context, query string, userID int64, isAdmin bool, limit int) ([]SearchHit, error) {
	if limit <= 0 || limit > 200 {
		limit = 50
	}
	q := normalizeFTSQuery(query)
	if s.isPostgres() {
		if q = pgTSQuery(query, "&"); q == "" {
			return []SearchHit{}, nil
		}
	}
	args := append([]any{q}, repoViewerArgs(userID, isAdmin)...)
	args = append(args, limit)
	sqlText := `
		SELECT f.repo_id, COALESCE(o.name, u.username), r.name, f.ref, f.path,
		       snippet(file_index, 3, '<<', '>>', '…', 12)
		FROM file_index f
		JOIN repos r ON r.id = f.repo_id
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		WHERE file_index MATCH ? AND r.deleted_at = '' AND ` + readableRepo + `
		ORDER BY rank
		LIMIT ?`
	if s.isPostgres() {
		// tsvector twin of the FTS5 query (see migrations/postgres/0003).
		// The tsquery is bound first, in the FROM clause, so the argument
		// order matches the SQLite statement.
		sqlText = `
		SELECT f.repo_id, COALESCE(o.name, u.username), r.name, f.ref, f.path,
		       ts_headline('simple', f.content, tq.q,
		                   'StartSel=<<, StopSel=>>, MaxWords=12, MinWords=4, MaxFragments=1, FragmentDelimiter=…')
		FROM to_tsquery('simple', ?) AS tq(q)
		JOIN file_index f ON f.fts @@ tq.q
		JOIN repos r ON r.id = f.repo_id
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		WHERE r.deleted_at = '' AND ` + readableRepo + `
		ORDER BY ts_rank(f.fts, tq.q) DESC
		LIMIT ?`
	}
	rows, err := s.db.QueryContext(ctx, sqlText, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []SearchHit{}
	for rows.Next() {
		var h SearchHit
		if err := rows.Scan(&h.RepoID, &h.Owner, &h.Repo, &h.Ref, &h.Path, &h.Snippet); err != nil {
			return nil, err
		}
		out = append(out, h)
	}
	return out, rows.Err()
}

// SearchFilesInRepo runs a code search scoped to one repo. Used by AI flows
// (e.g. "find files relevant to this PR") where the caller already knows the
// repo and wants to feed bounded chunks of content to the model.
//
// `keywords` is a free-form, space-separated keyword string (the http layer's
// extractKeywords helper produces this). `maxBytesPerHit` truncates each
// snippet so a giant file doesn't blow the prompt budget.
func (s *Store) SearchFilesInRepo(ctx context.Context, repoID int64, ref string, keywords string, limit, maxBytesPerHit int) ([]SearchHit, error) {
	if limit <= 0 || limit > 50 {
		limit = 10
	}
	if maxBytesPerHit <= 0 {
		maxBytesPerHit = 4000
	}
	tokens := strings.Fields(keywords)
	if len(tokens) == 0 {
		return []SearchHit{}, nil
	}
	parts := make([]string, 0, len(tokens))
	for _, k := range tokens {
		k = strings.ReplaceAll(k, `"`, `""`)
		parts = append(parts, `"`+k+`"*`)
	}
	q := strings.Join(parts, " OR ")
	if s.isPostgres() {
		if q = pgTSQuery(keywords, "|"); q == "" {
			return []SearchHit{}, nil
		}
	}

	args := []any{repoID, q, limit}
	refClause := ""
	if ref != "" {
		refClause = "AND f.ref = ? "
		args = []any{repoID, ref, q, limit}
	}
	sqlText := `
		SELECT f.repo_id, u.username, r.name, f.ref, f.path, f.content
		FROM file_index f
		JOIN repos r ON r.id = f.repo_id
		JOIN users u ON u.id = r.owner_id
		WHERE f.repo_id = ? ` + refClause + ` AND file_index MATCH ?
		ORDER BY rank
		LIMIT ?`
	if s.isPostgres() {
		sqlText = `
		SELECT f.repo_id, u.username, r.name, f.ref, f.path, f.content
		FROM to_tsquery('simple', ?) AS tq(q)
		JOIN file_index f ON f.fts @@ tq.q
		JOIN repos r ON r.id = f.repo_id
		JOIN users u ON u.id = r.owner_id
		WHERE f.repo_id = ? ` + refClause + `
		ORDER BY ts_rank(f.fts, tq.q) DESC
		LIMIT ?`
		args = []any{q, repoID, limit}
		if ref != "" {
			args = []any{q, repoID, ref, limit}
		}
	}
	rows, err := s.db.QueryContext(ctx, sqlText, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []SearchHit{}
	for rows.Next() {
		var h SearchHit
		var content string
		if err := rows.Scan(&h.RepoID, &h.Owner, &h.Repo, &h.Ref, &h.Path, &content); err != nil {
			return nil, err
		}
		if len(content) > maxBytesPerHit {
			content = content[:maxBytesPerHit]
		}
		h.Body = content
		out = append(out, h)
	}
	return out, rows.Err()
}

// --- Site-wide entity search (users + repos in addition to file content) ---

func (s *Store) IndexEntity(ctx context.Context, kind string, id int64, name, description string) error {
	if _, err := s.db.ExecContext(ctx,
		`DELETE FROM entity_index WHERE kind = ? AND id = ?`, kind, id); err != nil {
		return err
	}
	_, err := s.db.ExecContext(ctx,
		`INSERT INTO entity_index (kind, id, name, description) VALUES (?, ?, ?, ?)`,
		kind, id, name, description)
	return err
}

func (s *Store) RemoveEntityFromIndex(ctx context.Context, kind string, id int64) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM entity_index WHERE kind = ? AND id = ?`, kind, id)
	return err
}

type EntityHit struct {
	Kind        string `json:"kind"` // 'user' | 'repo'
	ID          int64  `json:"id"`
	Name        string `json:"name"`
	Description string `json:"description"`
}

func (s *Store) SearchEntities(ctx context.Context, query string, viewerID int64, viewerIsAdmin bool, limit int) ([]EntityHit, error) {
	if limit <= 0 || limit > 100 {
		limit = 20
	}
	q := normalizeFTSQuery(query)
	const visibility = `(e.kind <> 'repo' OR (r.deleted_at = '' AND ` + readableRepo + `))
		AND NOT EXISTS (SELECT 1 FROM users hidden WHERE e.kind = 'user' AND hidden.id = e.id AND hidden.deleted_at <> '')`
	sqlText := `
		SELECT e.kind, e.id, e.name, e.description FROM entity_index e
		LEFT JOIN repos r ON e.kind = 'repo' AND r.id = e.id
		WHERE entity_index MATCH ? AND ` + visibility + ` ORDER BY rank LIMIT ?`
	if s.isPostgres() {
		if q = pgTSQuery(query, "&"); q == "" {
			return []EntityHit{}, nil
		}
		sqlText = `
		SELECT e.kind, e.id, e.name, e.description
		FROM to_tsquery('simple', ?) AS tq(q)
		JOIN entity_index e ON e.fts @@ tq.q
		LEFT JOIN repos r ON e.kind = 'repo' AND r.id = e.id
		WHERE ` + visibility + `
		ORDER BY ts_rank(e.fts, tq.q) DESC LIMIT ?`
	}
	args := append([]any{q}, repoViewerArgs(viewerID, viewerIsAdmin)...)
	rows, err := s.db.QueryContext(ctx, sqlText, append(args, limit)...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []EntityHit{}
	for rows.Next() {
		var h EntityHit
		if err := rows.Scan(&h.Kind, &h.ID, &h.Name, &h.Description); err != nil {
			return nil, err
		}
		out = append(out, h)
	}
	return out, rows.Err()
}

// --- Maintenance mode ---

type SiteSettings struct {
	Maintenance        bool      `json:"maintenance"`
	MaintenanceMsg     string    `json:"maintenance_msg"`
	AllowRegistration  bool      `json:"allow_registration"`
	DefaultRepoPrivate bool      `json:"default_repo_private"`
	SiteName           string    `json:"site_name"`
	UpdatedAt          time.Time `json:"updated_at"`
}

func (s *Store) GetSiteSettings(ctx context.Context) (*SiteSettings, error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT maintenance, maintenance_msg, allow_registration, default_repo_private, site_name, updated_at FROM site_settings WHERE id = 1`)
	var ss SiteSettings
	var maint, allowReg, defPriv int
	var updated string
	if err := row.Scan(&maint, &ss.MaintenanceMsg, &allowReg, &defPriv, &ss.SiteName, &updated); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return &SiteSettings{}, nil
		}
		return nil, err
	}
	ss.Maintenance = maint != 0
	ss.AllowRegistration = allowReg != 0
	ss.DefaultRepoPrivate = defPriv != 0
	ss.UpdatedAt = parseTime(updated)
	return &ss, nil
}

func (s *Store) SetMaintenance(ctx context.Context, enabled bool, msg string) error {
	if msg == "" {
		msg = "The site is undergoing maintenance."
	}
	_, err := s.db.ExecContext(ctx,
		`UPDATE site_settings SET maintenance = ?, maintenance_msg = ?, updated_at = ? WHERE id = 1`,
		boolToInt(enabled), msg, nowUTC())
	return err
}

// SetAllowRegistration toggles whether the public /register endpoint is open.
func (s *Store) SetAllowRegistration(ctx context.Context, allow bool) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE site_settings SET allow_registration = ?, updated_at = ? WHERE id = 1`,
		boolToInt(allow), nowUTC())
	return err
}

// SetSiteName changes the brand shown in the login/register page header.
func (s *Store) SetSiteName(ctx context.Context, name string) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE site_settings SET site_name = ?, updated_at = ? WHERE id = 1`,
		name, nowUTC())
	return err
}

// SetDefaultRepoPrivate sets the visibility used for new repos when the
// caller doesn't specify one (web form, /api/repos with is_private omitted).
func (s *Store) SetDefaultRepoPrivate(ctx context.Context, priv bool) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE site_settings SET default_repo_private = ?, updated_at = ? WHERE id = 1`,
		boolToInt(priv), nowUTC())
	return err
}

// CountUsers returns the total number of users in the system.
// Used by the first-run setup wizard.
func (s *Store) CountUsers(ctx context.Context) (int, error) {
	var n int
	err := s.db.QueryRowContext(ctx, `SELECT COUNT(*) FROM users`).Scan(&n)
	return n, err
}

// --- 2FA TOTP ---

func (s *Store) SetTOTPSecret(ctx context.Context, userID int64, secret string, enabled bool) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE users SET totp_secret = ?, totp_enabled = ?, updated_at = ? WHERE id = ?`,
		secret, boolToInt(enabled), nowUTC(), userID)
	return err
}

func (s *Store) GetTOTP(ctx context.Context, userID int64) (secret string, enabled bool, err error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT totp_secret, totp_enabled FROM users WHERE id = ?`, userID)
	var en int
	if err := row.Scan(&secret, &en); err != nil {
		return "", false, err
	}
	return secret, en != 0, nil
}

// --- GPG keys + signature cache ---

type GPGKey struct {
	ID          int64
	UserID      int64
	KeyID       string
	Fingerprint string
	PublicKey   string
	Emails      string
	CreatedAt   time.Time
}

func (s *Store) AddGPGKey(ctx context.Context, userID int64, keyID, fingerprint, pubKey, emails string) (int64, error) {
	if keyID == "" || fingerprint == "" || pubKey == "" {
		return 0, fmt.Errorf("key_id, fingerprint, public_key required")
	}
	id, err := insertID(ctx, s.db,
		`INSERT INTO gpg_keys (user_id, key_id, fingerprint, public_key, emails, created_at)
		 VALUES (?, ?, ?, ?, ?, ?)`,
		userID, keyID, fingerprint, pubKey, emails, nowUTC())
	if err != nil {
		return 0, err
	}
	return id, nil
}

func (s *Store) ListGPGKeys(ctx context.Context, userID int64) ([]*GPGKey, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, user_id, key_id, fingerprint, public_key, emails, created_at
		 FROM gpg_keys WHERE user_id = ? ORDER BY created_at DESC`, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*GPGKey{}
	for rows.Next() {
		var g GPGKey
		var created string
		if err := rows.Scan(&g.ID, &g.UserID, &g.KeyID, &g.Fingerprint, &g.PublicKey, &g.Emails, &created); err != nil {
			return nil, err
		}
		g.CreatedAt = parseTime(created)
		out = append(out, &g)
	}
	return out, rows.Err()
}

// CommitVerificationKeys includes historical public keys, so closing a user
// account does not change signature verification for its existing commits.
func (s *Store) CommitVerificationKeys(ctx context.Context) ([]string, error) {
	rows, err := s.readDB().QueryContext(ctx, `SELECT public_key FROM gpg_keys ORDER BY id`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var keys []string
	for rows.Next() {
		var key string
		if err := rows.Scan(&key); err != nil {
			return nil, err
		}
		keys = append(keys, key)
	}
	return keys, rows.Err()
}

func (s *Store) DeleteGPGKey(ctx context.Context, userID, id int64) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM gpg_keys WHERE id = ? AND user_id = ?`, id, userID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

// FindGPGKeyByID returns a public key matching the given key ID (long or fingerprint).
func (s *Store) FindGPGKeyByID(ctx context.Context, keyID string) (*GPGKey, error) {
	row := s.db.QueryRowContext(ctx, `
		SELECT id, user_id, key_id, fingerprint, public_key, emails, created_at
		FROM gpg_keys WHERE key_id = ? OR fingerprint = ? OR LOWER(fingerprint) LIKE LOWER(?)
		LIMIT 1`, keyID, keyID, "%"+keyID)
	var g GPGKey
	var created string
	if err := row.Scan(&g.ID, &g.UserID, &g.KeyID, &g.Fingerprint, &g.PublicKey, &g.Emails, &created); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	g.CreatedAt = parseTime(created)
	return &g, nil
}

// CommitSignature is the cached verification result for one commit.
type CommitSignature struct {
	RepoID    int64
	CommitSHA string
	Verified  bool
	Signer    string
	Method    string // 'gpg' | 'ssh' | ''
	CheckedAt time.Time
}

func (s *Store) GetCommitSignature(ctx context.Context, repoID int64, sha string) (*CommitSignature, error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT repo_id, commit_sha, verified, signer, method, checked_at
		 FROM commit_signatures WHERE repo_id = ? AND commit_sha = ?`, repoID, sha)
	var c CommitSignature
	var verified int
	var checked string
	if err := row.Scan(&c.RepoID, &c.CommitSHA, &verified, &c.Signer, &c.Method, &checked); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	c.Verified = verified != 0
	c.CheckedAt = parseTime(checked)
	return &c, nil
}

func (s *Store) PutCommitSignature(ctx context.Context, repoID int64, sha string, verified bool, signer, method string) error {
	_, err := s.db.ExecContext(ctx, `
		INSERT INTO commit_signatures (repo_id, commit_sha, verified, signer, method, checked_at)
		VALUES (?, ?, ?, ?, ?, ?)
		ON CONFLICT(repo_id, commit_sha) DO UPDATE SET
		  verified = excluded.verified, signer = excluded.signer, method = excluded.method, checked_at = excluded.checked_at`,
		repoID, sha, boolToInt(verified), signer, method, nowUTC())
	return err
}
