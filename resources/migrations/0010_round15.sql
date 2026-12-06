-- Round 15: web-based user creation (no more shell-only).

-- Public registration toggle. Default OFF for safety.
ALTER TABLE site_settings ADD COLUMN allow_registration INTEGER NOT NULL DEFAULT 0;

-- Default repo visibility for newly-registered users (when site allows
-- registration). 'private' is safer; admin can change it.
ALTER TABLE site_settings ADD COLUMN default_repo_private INTEGER NOT NULL DEFAULT 1;

-- Site display name shown in the login/register page header. Empty = "forged".
ALTER TABLE site_settings ADD COLUMN site_name TEXT NOT NULL DEFAULT '';
