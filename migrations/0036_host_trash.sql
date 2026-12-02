-- Host trash (proposal §7): a recoverable delete for Host Files.
--
-- A trashed item lives on the same volume it came from, inside the hidden
-- `.rast-trash` directory at the root of its host root, so trashing is a
-- same-filesystem rename (atomic, never a silent cross-volume copy) and
-- restoring it is the reverse rename. The row records where the item came
-- from; the item itself is stored on disk as `.rast-trash/<id>`.
CREATE TABLE IF NOT EXISTS host_trash (
    id TEXT PRIMARY KEY,
    root_id TEXT NOT NULL,
    original_path TEXT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('file', 'dir')),
    size_bytes INTEGER,
    trashed_by TEXT NOT NULL,
    trashed_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_host_trash_root
    ON host_trash (root_id, trashed_at DESC);
