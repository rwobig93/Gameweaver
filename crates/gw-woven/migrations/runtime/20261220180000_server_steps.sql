-- Launch steps that run besides a server's primary step, one row per step and launch. The
-- primary step stays in server_runtime, so an older Woven still adopts it after an update
-- rollback; it does not know this table and leaves these steps alone. Additive only
-- (docs/dev/adr/0003).

CREATE TABLE server_step_runtime (
    server_id TEXT NOT NULL,
    step_key TEXT NOT NULL,
    step_index INTEGER NOT NULL,
    channel_id TEXT NOT NULL UNIQUE,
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
    console_log_path TEXT,
    console_seq INTEGER NOT NULL DEFAULT 0,
    launched_at INTEGER NOT NULL,
    last_attached_at INTEGER,
    PRIMARY KEY (server_id, step_key)
);
