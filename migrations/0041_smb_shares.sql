-- RAST-managed Samba (SMB) shares and SMB account metadata.
-- Passwords are NEVER stored here: they are handed directly to `smbpasswd`
-- over stdin inside the privileged storage helper.

CREATE TABLE IF NOT EXISTS smb_shares (
    id TEXT PRIMARY KEY,
    share_name TEXT NOT NULL UNIQUE,
    host_root_id TEXT NOT NULL REFERENCES host_roots(id) ON DELETE CASCADE,
    relative_path TEXT NOT NULL DEFAULT '',
    resolved_path TEXT NOT NULL,
    comment TEXT NOT NULL DEFAULT '',
    read_only INTEGER NOT NULL DEFAULT 1,
    guest_ok INTEGER NOT NULL DEFAULT 0,
    browseable INTEGER NOT NULL DEFAULT 1,
    valid_users_json TEXT NOT NULL DEFAULT '[]',
    enabled INTEGER NOT NULL DEFAULT 1,
    created_by INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS smb_accounts (
    username TEXT PRIMARY KEY,
    note TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1,
    updated_at INTEGER NOT NULL
);
