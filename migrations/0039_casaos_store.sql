-- CasaOS App Store (separate second app market alongside RAST Package Center).
-- Stores synced .zip catalog repositories, parsed app metadata + Compose
-- templates, and synced categories. Completely independent of `packages`.

CREATE TABLE IF NOT EXISTS casa_store_sources (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    url TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL DEFAULT 'custom',
    enabled INTEGER NOT NULL DEFAULT 1,
    last_synced_at INTEGER,
    last_error TEXT NOT NULL DEFAULT '',
    app_count INTEGER NOT NULL DEFAULT 0,
    etag TEXT NOT NULL DEFAULT '',
    sha256 TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS casa_store_apps (
    id TEXT PRIMARY KEY,
    source_id TEXT NOT NULL REFERENCES casa_store_sources(id) ON DELETE CASCADE,
    app_id TEXT NOT NULL,
    title TEXT NOT NULL,
    tagline TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    category TEXT NOT NULL DEFAULT 'Other',
    developer TEXT NOT NULL DEFAULT '',
    author TEXT NOT NULL DEFAULT '',
    icon_url TEXT NOT NULL DEFAULT '',
    thumbnail_url TEXT NOT NULL DEFAULT '',
    screenshots_json TEXT NOT NULL DEFAULT '[]',
    architectures_json TEXT NOT NULL DEFAULT '[]',
    main_service TEXT NOT NULL DEFAULT '',
    port_map TEXT NOT NULL DEFAULT '',
    scheme TEXT NOT NULL DEFAULT 'http',
    index_path TEXT NOT NULL DEFAULT '/',
    tips_json TEXT NOT NULL DEFAULT '{}',
    compose_yaml TEXT NOT NULL,
    raw_metadata_json TEXT NOT NULL DEFAULT '{}',
    featured INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL,
    UNIQUE(source_id, app_id)
);

CREATE INDEX IF NOT EXISTS idx_casa_store_apps_source
    ON casa_store_apps(source_id);
CREATE INDEX IF NOT EXISTS idx_casa_store_apps_category
    ON casa_store_apps(category);
CREATE INDEX IF NOT EXISTS idx_casa_store_apps_featured
    ON casa_store_apps(featured);

CREATE TABLE IF NOT EXISTS casa_store_categories (
    name TEXT PRIMARY KEY,
    font TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    app_count INTEGER NOT NULL DEFAULT 0
);

-- Pre-seed standard CasaOS store feeds (admin can toggle or add custom URLs).
INSERT OR IGNORE INTO casa_store_sources
    (id, name, url, kind, enabled, created_at, updated_at)
VALUES
    ('official', 'CasaOS Official Store', 'https://casaos.app/store/main.zip', 'official', 1, 0, 0),
    ('bigbear', 'BigBearCasaOS', 'https://github.com/bigbeartechworld/big-bear-casaos/archive/refs/heads/master.zip', 'community', 1, 0, 0),
    ('linuxserver', 'LinuxServer CasaOS Store', 'https://casaos-appstore.paodayag.dev/linuxserver.zip', 'community', 1, 0, 0);
