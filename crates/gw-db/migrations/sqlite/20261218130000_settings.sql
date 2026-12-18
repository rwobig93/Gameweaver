-- Runtime settings changed by administrators. One row per setting that differs from its
-- default: a plain value as JSON text, or for sensitive settings the id of a sealed secret.
-- The version changes with every write, so other server processes notice a change cheaply.
CREATE TABLE settings (
    key TEXT PRIMARY KEY NOT NULL,
    value_json TEXT,
    secret_id TEXT REFERENCES secrets (id) ON DELETE RESTRICT,
    version BIGINT NOT NULL DEFAULT 1,
    updated_by TEXT REFERENCES users (id) ON DELETE SET NULL,
    updated_at TEXT NOT NULL,
    CHECK ((value_json IS NULL) <> (secret_id IS NULL))
);
