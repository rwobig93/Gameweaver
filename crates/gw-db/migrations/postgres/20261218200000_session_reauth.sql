-- When the session last confirmed its account at an identity provider. Starting an
-- authenticator enrollment for an account without a password needs it to be recent.
ALTER TABLE sessions ADD COLUMN reauthenticated_at TEXT;
