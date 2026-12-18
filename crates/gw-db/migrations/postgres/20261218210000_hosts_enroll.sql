-- Woven hosts. A host is created by enrollment and owned by the account that made the
-- enrollment token; the owner also holds the owner grant on it. A disabled host keeps its row
-- but every certificate it holds is revoked.
CREATE TABLE hosts (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 128),
    owner_id TEXT REFERENCES users (id) ON DELETE SET NULL,
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    os TEXT NOT NULL DEFAULT '' CHECK (length(os) <= 32),
    arch TEXT NOT NULL DEFAULT '' CHECK (length(arch) <= 32),
    woven_version TEXT NOT NULL DEFAULT '' CHECK (length(woven_version) <= 64),
    last_seen_at TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX hosts_owner_id ON hosts (owner_id);

-- One-time enrollment tokens, stored as SHA-256 only. A token is consumed by setting used_at;
-- the row stays as a record of which host it enrolled. Expired, unused rows are deleted by a job.
CREATE TABLE enroll_tokens (
    id TEXT PRIMARY KEY NOT NULL,
    token_hash BYTEA NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    created_by TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    label TEXT NOT NULL DEFAULT '' CHECK (length(label) <= 64),
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    used_at TEXT,
    used_by_host TEXT REFERENCES hosts (id) ON DELETE SET NULL
);

CREATE INDEX enroll_tokens_created_by ON enroll_tokens (created_by);
CREATE INDEX enroll_tokens_expires_at ON enroll_tokens (expires_at);

-- The internal certificate authority that signs Woven client certificates and the Woven
-- listener certificate. The private key is sealed in secrets. Rows that are not retired form
-- the trust bundle handed to Woven; exactly one of them signs.
CREATE TABLE woven_ca (
    id TEXT PRIMARY KEY NOT NULL,
    cert_pem TEXT NOT NULL,
    spki_sha256 TEXT NOT NULL UNIQUE CHECK (length(spki_sha256) = 64),
    key_secret_id TEXT NOT NULL REFERENCES secrets (id),
    active BOOLEAN NOT NULL DEFAULT FALSE,
    not_after TEXT NOT NULL,
    created_at TEXT NOT NULL,
    retired_at TEXT,
    CHECK (NOT active OR retired_at IS NULL)
);

CREATE UNIQUE INDEX woven_ca_one_active ON woven_ca (active) WHERE active;

-- Client certificates issued to Woven hosts, by serial (lowercase hex). A connection is
-- accepted only for a known, unrevoked, unexpired serial of an enabled host.
CREATE TABLE woven_certs (
    serial TEXT PRIMARY KEY NOT NULL CHECK (length(serial) BETWEEN 2 AND 64),
    host_id TEXT NOT NULL REFERENCES hosts (id) ON DELETE CASCADE,
    issued_at TEXT NOT NULL,
    not_after TEXT NOT NULL,
    revoked_at TEXT
);

CREATE INDEX woven_certs_host_id ON woven_certs (host_id);
