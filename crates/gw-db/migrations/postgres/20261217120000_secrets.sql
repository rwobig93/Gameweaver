-- Envelope-encrypted secrets, referenced by id from the rows that own them.
CREATE TABLE secrets (
    id TEXT PRIMARY KEY NOT NULL,
    key_id TEXT NOT NULL,
    wrapped_dek BYTEA NOT NULL,
    nonce BYTEA NOT NULL,
    ciphertext BYTEA NOT NULL,
    aad_hash BYTEA NOT NULL,
    created_at TEXT NOT NULL DEFAULT (to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"'))
);

CREATE INDEX secrets_key_id ON secrets (key_id);

-- Id of the key-encryption key that wraps every row in secrets; at most one row.
CREATE TABLE secret_kek (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    active_key_id TEXT NOT NULL
);
