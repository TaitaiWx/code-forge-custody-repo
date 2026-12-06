ALTER TABLE orgs ADD COLUMN secret_protection_mode TEXT NOT NULL DEFAULT 'disabled'
    CHECK (secret_protection_mode IN ('disabled', 'monitor', 'block'));
