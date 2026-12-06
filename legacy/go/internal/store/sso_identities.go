package store

import (
	"context"
	"crypto/rand"
	"database/sql"
	"errors"
	"strings"
)

var (
	ErrExternalEmailInUse          = errors.New("this email belongs to an existing account; sign in to Forge and link the identity from Account settings")
	ErrExternalAccountDisabled     = errors.New("this account has been disabled; contact an administrator")
	ErrExternalIdentityUnavailable = errors.New("this external identity is unavailable; sign in with an existing method")
	ErrExternalIdentityInUse       = errors.New("this external identity cannot be linked to this account")
	ErrLastExternalLogin           = errors.New("link another enabled identity or verify an available local sign-in method before unlinking")
)

type SSOIdentityClaim struct {
	Provider          string
	Issuer            string
	Subject           string
	Email             string
	PreferredUsername string
}

type SSOIdentity struct {
	ID        int64  `json:"id"`
	Provider  string `json:"provider"`
	Issuer    string `json:"-"`
	Available bool   `json:"available"`
	Email     string `json:"email"`
	CreatedAt string `json:"created_at"`
	UserID    int64  `json:"-"`
	revokedAt string
	deletedAt string
}

const ssoIdentityCols = `i.id, i.provider, i.issuer, i.email, i.created_at, i.user_id, i.revoked_at, u.deleted_at`

type SSOLoginMethod struct {
	Provider string
	Issuer   string
	Version  *SSOProviderVersion
}

func scanSSOIdentity(row rowScanner) (SSOIdentity, error) {
	var identity SSOIdentity
	err := row.Scan(&identity.ID, &identity.Provider, &identity.Issuer, &identity.Email, &identity.CreatedAt,
		&identity.UserID, &identity.revokedAt, &identity.deletedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return identity, ErrNotFound
	}
	return identity, err
}

func (s *Store) ListSSOIdentities(ctx context.Context, userID int64) ([]SSOIdentity, error) {
	rows, err := s.db.QueryContext(ctx, `SELECT `+ssoIdentityCols+`
		FROM identities i JOIN users u ON u.id = i.user_id WHERE i.user_id = ? AND i.revoked_at = ''
		AND (i.provider LIKE 'oidc:%' OR i.provider LIKE 'saml:%') ORDER BY i.id`, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	identities := []SSOIdentity{}
	for rows.Next() {
		identity, err := scanSSOIdentity(rows)
		if err != nil {
			return nil, err
		}
		identities = append(identities, identity)
	}
	return identities, rows.Err()
}

func findSSOIdentity(ctx context.Context, q queryRower, provider, subject string) (SSOIdentity, error) {
	return scanSSOIdentity(q.QueryRowContext(ctx, `SELECT `+ssoIdentityCols+`
		FROM identities i JOIN users u ON u.id = i.user_id WHERE i.provider = ? AND i.sub = ?`, provider, subject))
}

func checkSSOIdentity(identity SSOIdentity, claim SSOIdentityClaim) error {
	if identity.deletedAt != "" {
		return ErrExternalAccountDisabled
	}
	if identity.revokedAt != "" || identity.Issuer != "" && identity.Issuer != claim.Issuer {
		return ErrExternalIdentityUnavailable
	}
	return nil
}

// ResolveSSOIdentity uses the existing issuer and subject binding. Only a
// new email can create an account. The user and identity commit together.
func (s *Store) ResolveSSOIdentity(ctx context.Context, claim SSOIdentityClaim, version *SSOProviderVersion) (SSOIdentity, error) {
	if claim.Issuer == "" || claim.Subject == "" {
		return SSOIdentity{}, ErrExternalIdentityUnavailable
	}
	identity, err := findSSOIdentity(ctx, s.db, claim.Provider, claim.Subject)
	if err == nil && identity.Issuer != "" {
		return identity, checkSSOIdentity(identity, claim)
	}
	if err != nil && !errors.Is(err, ErrNotFound) {
		return identity, err
	}
	var hash string
	if errors.Is(err, ErrNotFound) {
		if claim.Email == "" {
			return identity, errors.New("an email address is required to create a new account")
		}
		hash, err = HashPassword(rand.Text())
		if err != nil {
			return identity, err
		}
	}
	return s.pinOrProvisionSSOIdentity(ctx, claim, hash, version)
}

func (s *Store) pinOrProvisionSSOIdentity(ctx context.Context, claim SSOIdentityClaim, hash string, version *SSOProviderVersion) (SSOIdentity, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return SSOIdentity{}, err
	}
	defer tx.Rollback()
	if err := lockAccountChanges(ctx, tx); err != nil {
		return SSOIdentity{}, err
	}
	if err := s.lockSSOProviderVersion(ctx, tx, version); err != nil {
		return SSOIdentity{}, err
	}
	identity, err := findSSOIdentity(ctx, tx, claim.Provider, claim.Subject)
	if err == nil {
		if err := checkSSOIdentity(identity, claim); err != nil {
			return identity, err
		}
		// Older installations did not persist issuer. Pin it on the first
		// successful login using the enabled provider after the upgrade.
		if identity.Issuer == "" {
			if err := claimSSOSubject(ctx, tx, claim, identity.UserID); err != nil {
				return identity, err
			}
			res, err := tx.ExecContext(ctx, `UPDATE identities SET issuer = ? WHERE id = ? AND issuer = '' AND revoked_at = ''`,
				claim.Issuer, identity.ID)
			if err := checkCredentialRow(res, err); err != nil {
				return identity, err
			}
			identity.Issuer = claim.Issuer
		}
		return identity, tx.Commit()
	}
	if !errors.Is(err, ErrNotFound) || hash == "" {
		return identity, err
	}
	if claim.Provider == "ldap" {
		// Keep the first account slot available for the installer.
		var initialized bool
		if err := tx.QueryRowContext(ctx, `SELECT EXISTS(SELECT 1 FROM users)`).Scan(&initialized); err != nil {
			return identity, err
		}
		if !initialized {
			return identity, ErrExternalIdentityUnavailable
		}
	}
	if _, err := ssoSubjectOwner(ctx, tx, claim); err == nil {
		return identity, ErrExternalIdentityUnavailable
	} else if !errors.Is(err, sql.ErrNoRows) {
		return identity, err
	}
	var deleted string
	err = tx.QueryRowContext(ctx, `SELECT deleted_at FROM users WHERE email = ?`, claim.Email).Scan(&deleted)
	switch {
	case err == nil && deleted != "":
		return SSOIdentity{}, ErrExternalAccountDisabled
	case err == nil:
		return SSOIdentity{}, ErrExternalEmailInUse
	case !errors.Is(err, sql.ErrNoRows):
		return SSOIdentity{}, err
	}
	username, err := pickAvailableUsername(ctx, tx, claim.PreferredUsername, claim.Email)
	if err != nil {
		return identity, err
	}
	now := nowUTC()
	userID, err := insertID(ctx, tx, `INSERT INTO users(username, email, password_hash, is_admin, auth_source, created_at, updated_at)
		VALUES (?, ?, ?, 0, ?, ?, ?) ON CONFLICT DO NOTHING`, username, claim.Email, hash, claim.Provider, now, now)
	if errors.Is(err, sql.ErrNoRows) {
		return identity, ErrExternalEmailInUse
	}
	if err != nil {
		return identity, err
	}
	if err := claimSSOSubject(ctx, tx, claim, userID); err != nil {
		return identity, err
	}
	id, err := insertID(ctx, tx, `INSERT INTO identities(user_id, provider, issuer, sub, email, created_at)
		VALUES (?, ?, ?, ?, ?, ?)`, userID, claim.Provider, claim.Issuer, claim.Subject, claim.Email, now)
	if err != nil {
		return identity, err
	}
	return SSOIdentity{ID: id, UserID: userID, Provider: claim.Provider, Issuer: claim.Issuer, Email: claim.Email, CreatedAt: now}, tx.Commit()
}

func (s *Store) BindSSOIdentity(ctx context.Context, userID int64, session, verification string, claim SSOIdentityClaim, version *SSOProviderVersion) (SSOIdentity, error) {
	if claim.Issuer == "" || claim.Subject == "" {
		return SSOIdentity{}, ErrExternalIdentityUnavailable
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return SSOIdentity{}, err
	}
	defer tx.Rollback()
	if err := s.lockCredentialManagement(ctx, tx, userID, session, verification); err != nil {
		return SSOIdentity{}, err
	}
	if err := s.lockSSOProviderVersion(ctx, tx, version); err != nil {
		return SSOIdentity{}, err
	}
	if err := claimSSOSubject(ctx, tx, claim, userID); err != nil {
		return SSOIdentity{}, err
	}
	now := nowUTC()
	id, err := insertID(ctx, tx, `INSERT INTO identities(user_id, provider, issuer, sub, email, created_at)
		VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(provider, sub) DO UPDATE SET
			issuer = excluded.issuer, email = excluded.email, revoked_at = ''
		WHERE identities.user_id = excluded.user_id
		  AND (identities.issuer = '' OR identities.issuer = excluded.issuer)`,
		userID, claim.Provider, claim.Issuer, claim.Subject, claim.Email, now)
	if errors.Is(err, sql.ErrNoRows) {
		return SSOIdentity{}, ErrExternalIdentityInUse
	}
	if err != nil {
		return SSOIdentity{}, err
	}
	identity, err := findSSOIdentity(ctx, tx, claim.Provider, claim.Subject)
	if err != nil {
		return identity, err
	}
	identity.ID = id
	return identity, tx.Commit()
}

func ssoSubjectNamespace(claim SSOIdentityClaim) string {
	kind, _, _ := strings.Cut(claim.Provider, ":")
	return kind
}

func ssoSubjectOwner(ctx context.Context, q queryRower, claim SSOIdentityClaim) (int64, error) {
	var owner int64
	err := q.QueryRowContext(ctx, `SELECT user_id FROM sso_subject_owners WHERE kind = ? AND issuer = ? AND subject = ?`,
		ssoSubjectNamespace(claim), claim.Issuer, claim.Subject).Scan(&owner)
	return owner, err
}

func claimSSOSubject(ctx context.Context, tx *sql.Tx, claim SSOIdentityClaim, userID int64) error {
	if _, err := tx.ExecContext(ctx, `INSERT INTO sso_subject_owners(kind, issuer, subject, user_id)
		VALUES (?, ?, ?, ?) ON CONFLICT(kind, issuer, subject) DO NOTHING`,
		ssoSubjectNamespace(claim), claim.Issuer, claim.Subject, userID); err != nil {
		return err
	}
	owner, err := ssoSubjectOwner(ctx, tx, claim)
	if err != nil {
		return err
	}
	if owner != userID {
		return ErrExternalIdentityInUse
	}
	return nil
}

func (s *Store) UnlinkSSOIdentity(ctx context.Context, userID, id int64, session, verification string, hasLocalProof bool, enabledMethods []SSOLoginMethod) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if err := s.lockCredentialManagement(ctx, tx, userID, session, verification); err != nil {
		return err
	}
	if err := checkCredentialRow(tx.ExecContext(ctx, `UPDATE identities SET revoked_at = ?
		WHERE id = ? AND user_id = ? AND revoked_at = '' AND (provider LIKE 'oidc:%' OR provider LIKE 'saml:%')`, nowUTC(), id, userID)); err != nil {
		return err
	}
	alternate, err := s.hasAlternateSSOLogin(ctx, tx, userID, enabledMethods)
	if err != nil {
		return err
	}
	if !alternate {
		var blocked bool
		err := tx.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM users u WHERE u.id = ?
			AND ((u.totp_enabled = 0 AND EXISTS (SELECT 1 FROM site_settings WHERE id = 1 AND require_2fa_global = 1))
			  OR EXISTS (SELECT 1 FROM org_members m JOIN orgs o ON o.id = m.org_id
			     WHERE m.user_id = u.id AND (o.require_sso = 1 OR (o.require_2fa = 1 AND u.totp_enabled = 0)))))`, userID).Scan(&blocked)
		if err != nil {
			return err
		}
		if !hasLocalProof || blocked {
			return ErrLastExternalLogin
		}
	}
	for _, query := range []string{`DELETE FROM sessions WHERE user_id = ?`, `DELETE FROM auth_challenges WHERE user_id = ?`} {
		if _, err := tx.ExecContext(ctx, query, userID); err != nil {
			return err
		}
	}
	return tx.Commit()
}

func (s *Store) hasAlternateSSOLogin(ctx context.Context, tx *sql.Tx, userID int64, methods []SSOLoginMethod) (bool, error) {
	for _, method := range methods {
		var found bool
		err := tx.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM identities WHERE user_id = ? AND revoked_at = ''
			AND provider = ? AND (issuer = ? OR (provider = 'ldap' AND issuer = '')))`,
			userID, method.Provider, method.Issuer).Scan(&found)
		if err != nil {
			return false, err
		}
		if !found {
			continue
		}
		err = s.lockSSOProviderVersion(ctx, tx, method.Version)
		if !errors.Is(err, ErrSSOProviderChanged) {
			return err == nil, err
		}
	}
	return false, nil
}

func (s *Store) lockSSOProviderVersion(ctx context.Context, tx *sql.Tx, version *SSOProviderVersion) error {
	if version == nil {
		return nil
	}
	query := `SELECT id FROM sso_providers WHERE ` + ssoProviderVersionFilter
	if s.isPostgres() {
		query += ` FOR SHARE`
	}
	var id int64
	err := tx.QueryRowContext(ctx, query, version.ID, version.Revision, version.UpdatedAt).Scan(&id)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrSSOProviderChanged
	}
	return err
}
