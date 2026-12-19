-- Steam apps the catalogue sync gave up on. An excluded app is skipped before any detail
-- fetch until next_recheck_at passes; a null next_recheck_at excludes it for good.
CREATE TABLE steam_import_failures (
    app_id BIGINT PRIMARY KEY NOT NULL CHECK (app_id > 0),
    name TEXT NOT NULL DEFAULT '' CHECK (length(name) <= 128),
    reason TEXT NOT NULL CHECK (reason IN ('not_game', 'no_server', 'no_match', 'ambiguous', 'error')),
    failure_count INTEGER NOT NULL CHECK (failure_count > 0),
    last_attempt_at TEXT NOT NULL,
    next_recheck_at TEXT,
    excluded BOOLEAN NOT NULL DEFAULT FALSE
);

CREATE INDEX steam_import_failures_excluded ON steam_import_failures (excluded, next_recheck_at);
