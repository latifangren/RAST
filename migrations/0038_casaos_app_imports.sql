-- CasaOS app imports (Tahap 5 step 2): metadata-only records of CasaOS
-- applications imported from their Compose mappings (proposal §12).
-- Nothing here ever starts a container: the record holds the mapping
-- (services, volumes, ports, environment variable NAMES only — values
-- are never kept), and `autostart_state` records who owns the autostart
-- decision for that app (`casaos` until an explicit, confirmed handover).
-- Deleting an import removes the metadata record only.
CREATE TABLE IF NOT EXISTS casaos_app_imports (
    id TEXT PRIMARY KEY,
    app TEXT NOT NULL UNIQUE,
    slug TEXT NOT NULL UNIQUE,
    compose_path TEXT NOT NULL,
    mapping_json TEXT NOT NULL,
    autostart_state TEXT NOT NULL DEFAULT 'casaos'
        CHECK (autostart_state IN ('casaos', 'handed_over')),
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
