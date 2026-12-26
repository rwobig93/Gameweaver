-- Runtime state that must survive a Woven update rollback: running game servers keep running
-- while an older Woven opens this file. Changes are additive only (docs/dev/adr/0003).

CREATE TABLE server_runtime (
    server_id TEXT PRIMARY KEY NOT NULL,
    launch_id TEXT NOT NULL,
    runtime_kind TEXT NOT NULL,
    unit_name TEXT,
    invocation_id TEXT,
    main_pid INTEGER,
    shim_pid INTEGER,
    shim_created_at INTEGER,
    job_name TEXT,
    shim_version TEXT,
    shim_protocol INTEGER,
    ipc_secret_name TEXT NOT NULL,
    ports_json TEXT NOT NULL DEFAULT '[]',
    console_log_path TEXT,
    console_seq INTEGER NOT NULL DEFAULT 0,
    restart_count INTEGER NOT NULL DEFAULT 0,
    restart_window_started_at INTEGER,
    launched_at INTEGER NOT NULL,
    last_attached_at INTEGER
);

CREATE TABLE runtime_secrets (
    name TEXT PRIMARY KEY NOT NULL,
    ciphertext BLOB NOT NULL,
    nonce BLOB NOT NULL
);

-- status is received, running, succeeded, failed or canceled.
CREATE TABLE command_journal (
    command_id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL,
    received_at INTEGER NOT NULL,
    status TEXT NOT NULL,
    attempt INTEGER NOT NULL DEFAULT 0,
    finished_at INTEGER,
    result_json TEXT,
    acked_at INTEGER
);

CREATE INDEX command_journal_finished ON command_journal (finished_at);

CREATE TABLE host_boot (
    id INTEGER PRIMARY KEY NOT NULL CHECK (id = 1),
    boot_id TEXT NOT NULL,
    recorded_at INTEGER NOT NULL
);
