-- Envelope-encrypted secrets, referenced by id from the rows that own them.
CREATE TABLE secrets (
    id TEXT PRIMARY KEY NOT NULL,
    key_id TEXT NOT NULL,
    wrapped_dek BLOB NOT NULL,
    nonce BLOB NOT NULL,
    ciphertext BLOB NOT NULL,
    aad_hash BLOB NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE INDEX secrets_key_id ON secrets (key_id);

-- Id of the key-encryption key that wraps every row in secrets; at most one row.
CREATE TABLE secret_kek (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    active_key_id TEXT NOT NULL
);
