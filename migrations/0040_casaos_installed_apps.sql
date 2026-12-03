-- Installed CasaOS App Store instances managed as RAST Compose apps while
-- preserving CasaOS Compose project names, /DATA/AppData paths, WebUI launch
-- coordinates, and per-app ComposePolicy overrides.

CREATE TABLE IF NOT EXISTS casa_app_instances (
    id TEXT PRIMARY KEY,
    managed_app_id TEXT NOT NULL UNIQUE REFERENCES apps(id) ON DELETE CASCADE,
    store_app_id TEXT REFERENCES casa_store_apps(id) ON DELETE SET NULL,
    app_id TEXT NOT NULL,
    title TEXT NOT NULL,
    icon_url TEXT NOT NULL DEFAULT '',
    category TEXT NOT NULL DEFAULT '',
    tagline TEXT NOT NULL DEFAULT '',
    source_name TEXT NOT NULL DEFAULT 'custom',
    project_name TEXT NOT NULL UNIQUE,
    appdata_dir TEXT NOT NULL DEFAULT '',
    webui_scheme TEXT NOT NULL DEFAULT 'http',
    webui_port INTEGER,
    webui_index TEXT NOT NULL DEFAULT '/',
    compose_template TEXT NOT NULL DEFAULT '',
    overrides_json TEXT NOT NULL DEFAULT '{}',
    policy_json TEXT NOT NULL DEFAULT '{}',
    adopted_from_casaos INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_casa_app_instances_app_id ON casa_app_instances(app_id);
CREATE INDEX IF NOT EXISTS idx_casa_app_instances_store_app_id ON casa_app_instances(store_app_id);
