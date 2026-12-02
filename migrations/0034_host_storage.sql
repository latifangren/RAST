-- Host storage (Tahap 0-2): admin-approved host roots, desired mount state and
-- the operation journal. All tables are additive; nothing here changes the
-- existing File Station storage model (homes/shares/trash/quota).
--
-- `host_roots` stores the roots an administrator explicitly approved for Host
-- Files. Built-in roots (host `/` read-only, RAST storage read-only) are
-- synthesised by the server and never stored here.
-- `managed_mounts` stores desired mount state; the kernel mount table stays
-- the source of truth for what is actually mounted (Tahap 3 reconciles them).
-- `storage_operations` is the journal for disk operations (mount/format/pool);
-- destructive operations are not implemented yet (Tahap 3-4).
CREATE TABLE IF NOT EXISTS host_roots (
    id TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    path TEXT NOT NULL UNIQUE,
    mode TEXT NOT NULL CHECK (mode IN ('read-only', 'read-write')),
    mount_point TEXT,
    filesystem_uuid TEXT,
    created_by INTEGER NOT NULL REFERENCES users(id),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS managed_mounts (
    id TEXT PRIMARY KEY,
    filesystem_uuid TEXT,
    partition_uuid TEXT,
    device_wwn TEXT,
    last_device_path TEXT,
    mount_point TEXT NOT NULL UNIQUE,
    filesystem_type TEXT NOT NULL,
    mount_options TEXT NOT NULL DEFAULT '{}',
    desired_state TEXT NOT NULL CHECK (desired_state IN ('mounted', 'unmounted', 'absent')),
    created_by INTEGER NOT NULL REFERENCES users(id),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    last_error TEXT
);
CREATE TABLE IF NOT EXISTS storage_operations (
    id TEXT PRIMARY KEY,
    actor_user_id INTEGER NOT NULL REFERENCES users(id),
    operation TEXT NOT NULL,
    target_identity TEXT NOT NULL,
    request_summary TEXT NOT NULL DEFAULT '',
    state TEXT NOT NULL CHECK (state IN ('queued', 'preflight', 'awaiting_confirmation', 'applying', 'verified', 'succeeded', 'failed', 'cancelled')),
    idempotency_key TEXT UNIQUE,
    confirmation_hash TEXT,
    created_at INTEGER NOT NULL,
    started_at INTEGER,
    finished_at INTEGER,
    result_code TEXT,
    safe_error TEXT
);
