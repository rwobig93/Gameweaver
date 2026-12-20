-- IP allow and deny rules of the browser and API listener. One rule per (cidr, action);
-- cidr is the normalised network text (host bits cleared, IPv4-mapped IPv6 stored as IPv4).
-- Automatic rules are temporary denies created after repeated failed sign-ins or
-- registrations; an expired automatic rule is kept for a day so a repeat offender gets a
-- longer block. created_by is the account that added a manual rule.
CREATE TABLE ip_rules (
    id TEXT PRIMARY KEY NOT NULL,
    cidr TEXT NOT NULL CHECK (length(cidr) BETWEEN 1 AND 64),
    action TEXT NOT NULL CHECK (action IN ('allow', 'deny')),
    source TEXT NOT NULL CHECK (source IN ('manual', 'auto')),
    reason TEXT NOT NULL DEFAULT '' CHECK (length(reason) <= 256),
    expires_at TEXT,
    created_by TEXT REFERENCES users (id) ON DELETE SET NULL,
    created_at TEXT NOT NULL,
    hits BIGINT NOT NULL DEFAULT 0 CHECK (hits >= 0),
    CHECK (source = 'manual' OR (action = 'deny' AND expires_at IS NOT NULL))
);

CREATE UNIQUE INDEX ip_rules_cidr_action ON ip_rules (cidr, action);
CREATE INDEX ip_rules_expires_at ON ip_rules (expires_at) WHERE expires_at IS NOT NULL;
