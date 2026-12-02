-- Share bindings to host subfolders (proposal §7). Additive: shares
-- without a binding keep serving their `container_path`, and the binding
-- never changes `container_path` itself. Deleting a share or unregistering
-- its host root drops the binding (FK cascade); the share itself keeps
-- working on its container.
CREATE TABLE IF NOT EXISTS share_locations (
    share_id TEXT PRIMARY KEY REFERENCES shares(id) ON DELETE CASCADE,
    root_id TEXT NOT NULL REFERENCES host_roots(id) ON DELETE CASCADE,
    relative_path TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
