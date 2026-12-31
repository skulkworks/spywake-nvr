CREATE TABLE IF NOT EXISTS meta(
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    schema_version INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS timed_identity(
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    id TEXT NOT NULL,
    held_pictures INTEGER NOT NULL DEFAULT 0,
    verified INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS timed_packs(
    id INTEGER PRIMARY KEY,
    camera TEXT NOT NULL,
    path TEXT NOT NULL UNIQUE,
    first_us INTEGER NOT NULL,
    last_us INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    sealed INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_timed_packs_camera_sealed_last
    ON timed_packs(camera, sealed, last_us, id);
CREATE INDEX IF NOT EXISTS idx_timed_packs_sealed_last
    ON timed_packs(sealed, last_us, id);

CREATE TABLE IF NOT EXISTS timed_stills(
    camera TEXT NOT NULL,
    at_us INTEGER NOT NULL,
    pack INTEGER NOT NULL REFERENCES timed_packs(id) ON DELETE CASCADE,
    offset INTEGER NOT NULL,
    length INTEGER NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    media_type TEXT NOT NULL,
    PRIMARY KEY(camera, at_us)
);
CREATE INDEX IF NOT EXISTS idx_timed_stills_pack ON timed_stills(pack);

CREATE TABLE IF NOT EXISTS removed_cameras(
    camera TEXT PRIMARY KEY,
    files_pending INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS retired_cameras(
    camera TEXT PRIMARY KEY
);
