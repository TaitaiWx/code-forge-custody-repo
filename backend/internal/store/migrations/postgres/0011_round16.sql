-- Round 16: visibility + onboarding polish.

-- Track when each user last successfully signed in. NULL until first login.
ALTER TABLE users ADD COLUMN last_login_at TEXT;
