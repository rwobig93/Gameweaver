-- Results of install discovery scans: the executable and configuration candidates found in a
-- server's directory, kept until a person accepts or dismisses them. files_json holds the
-- scan as the host reported it; suggestions are computed from it when read. state is
-- `pending`, `accepted` or `dismissed`; resolved_by is the account that decided.
CREATE TABLE discovery_reports (
    id TEXT PRIMARY KEY NOT NULL,
    game_id TEXT NOT NULL REFERENCES games (id) ON DELETE CASCADE,
    server_id TEXT REFERENCES game_servers (id) ON DELETE SET NULL,
    host_os TEXT NOT NULL CHECK (host_os IN ('linux', 'windows')),
    files_json TEXT NOT NULL CHECK (length(files_json) <= 1048576),
    truncated BOOLEAN NOT NULL DEFAULT FALSE,
    skipped BIGINT NOT NULL DEFAULT 0 CHECK (skipped >= 0),
    state TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'accepted', 'dismissed')),
    created_at TEXT NOT NULL,
    resolved_at TEXT,
    resolved_by TEXT REFERENCES users (id) ON DELETE SET NULL
);

CREATE INDEX discovery_reports_game_id ON discovery_reports (game_id, created_at);
CREATE INDEX discovery_reports_server_id ON discovery_reports (server_id);
