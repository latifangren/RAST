-- External WebUI bookmarks only. No FK to managed apps, Compose or mounts.
CREATE TABLE app_shortcuts (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    icon_url TEXT NOT NULL DEFAULT '',
    url TEXT NOT NULL UNIQUE,
    container_ref TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);
