CREATE TABLE IF NOT EXISTS meta(singleton INTEGER PRIMARY KEY CHECK(singleton=1), schema_version INTEGER NOT NULL);
-- One row per analysis run: a live run lasts while the model package stays the same; a replay run is one replay command.
CREATE TABLE IF NOT EXISTS runs(
    id INTEGER PRIMARY KEY,
    uuid BLOB NOT NULL UNIQUE CHECK(length(uuid)=16),
    kind TEXT NOT NULL CHECK(kind IN ('live','replay')),
    model TEXT NOT NULL,                 -- name@version
    model_sha256 TEXT NOT NULL,          -- package_sha256 from the model manifest
    compute TEXT NOT NULL,               -- gpu, ane or all
    label TEXT,                          -- replay label given on the command line
    started_us INTEGER NOT NULL,
    ended_us INTEGER
);
-- Effective analysis settings of a camera from a time on, within a run.
CREATE TABLE IF NOT EXISTS camera_settings(
    camera TEXT NOT NULL, run INTEGER NOT NULL REFERENCES runs(id), from_us INTEGER NOT NULL,
    settings TEXT NOT NULL, sha256 TEXT NOT NULL,
    PRIMARY KEY(camera, run, from_us)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS tracks(
    id INTEGER PRIMARY KEY,
    uuid BLOB NOT NULL UNIQUE CHECK(length(uuid)=16),
    run INTEGER NOT NULL REFERENCES runs(id),
    camera TEXT NOT NULL,
    class INTEGER NOT NULL,
    start_us INTEGER NOT NULL,           -- first sent sample
    last_us INTEGER NOT NULL,            -- newest sent sample
    end_us INTEGER,                      -- equals last_us once ended
    end_reason TEXT,
    confirmed_us INTEGER,                -- third strong sighting; null for a track that was sent and never confirmed
    moved_us INTEGER,
    stationary_since_us INTEGER,
    max_confidence INTEGER NOT NULL CHECK(max_confidence BETWEEN 0 AND 65535),
    samples INTEGER NOT NULL DEFAULT 0,
    CHECK(last_us >= start_us),
    CHECK(end_us IS NULL OR end_us = last_us)
);
CREATE INDEX IF NOT EXISTS tracks_camera_last ON tracks(camera, last_us);
CREATE INDEX IF NOT EXISTS tracks_open ON tracks(id) WHERE end_us IS NULL;
-- Four indexes added while no database exists outside tests yet, so schema_version stays 1.
CREATE INDEX IF NOT EXISTS tracks_by_run ON tracks(run);
CREATE TABLE IF NOT EXISTS track_zones(
    track INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    zone TEXT NOT NULL, entered_us INTEGER NOT NULL,
    PRIMARY KEY(track, zone)
) WITHOUT ROWID;
-- Samples in chunks of at most 256 samples spanning at most 300 s (codec in 9.1.1).
CREATE TABLE IF NOT EXISTS sample_chunks(
    track INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    start_us INTEGER NOT NULL, end_us INTEGER NOT NULL,
    count INTEGER NOT NULL CHECK(count BETWEEN 1 AND 256),
    data BLOB NOT NULL CHECK(length(data) = count * 15),
    PRIMARY KEY(track, start_us)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS incidents(
    id INTEGER PRIMARY KEY,
    uuid BLOB NOT NULL UNIQUE CHECK(length(uuid)=16),
    run INTEGER NOT NULL REFERENCES runs(id),
    camera TEXT NOT NULL,
    kind TEXT NOT NULL,                  -- object, motion; later camera, doorbell, audio
    start_us INTEGER NOT NULL,           -- includes pre-roll
    end_us INTEGER,                      -- includes post-roll; null while open
    activity_start_us INTEGER NOT NULL,
    activity_end_us INTEGER NOT NULL,
    snapshot_uuid BLOB,                  -- newest snapshot
    motion_peak REAL,                    -- motion incidents
    motion_grid BLOB,                    -- motion incidents: 12 rows of 20 bits, 30 bytes
    end_reason TEXT,
    CHECK(activity_end_us >= activity_start_us)
);
CREATE INDEX IF NOT EXISTS incidents_camera_start ON incidents(camera, start_us);
CREATE INDEX IF NOT EXISTS incidents_start ON incidents(start_us);
CREATE INDEX IF NOT EXISTS incidents_open ON incidents(id) WHERE end_us IS NULL;
CREATE INDEX IF NOT EXISTS incidents_by_run ON incidents(run);
CREATE TABLE IF NOT EXISTS incident_tracks(
    incident INTEGER NOT NULL REFERENCES incidents(id) ON DELETE CASCADE,
    track INTEGER NOT NULL REFERENCES tracks(id),
    PRIMARY KEY(incident, track)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS incident_tracks_by_track ON incident_tracks(track);
CREATE TABLE IF NOT EXISTS incident_classes(
    incident INTEGER NOT NULL REFERENCES incidents(id) ON DELETE CASCADE,
    class INTEGER NOT NULL, parent INTEGER NOT NULL,
    PRIMARY KEY(incident, class)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS incident_classes_by_parent ON incident_classes(parent, incident);
CREATE TABLE IF NOT EXISTS incident_zones(
    incident INTEGER NOT NULL REFERENCES incidents(id) ON DELETE CASCADE,
    zone TEXT NOT NULL,
    PRIMARY KEY(incident, zone)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS packs(
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL CHECK(kind IN ('preview','snapshot')),
    camera TEXT NOT NULL,
    path TEXT NOT NULL UNIQUE,           -- relative to the analysis directory
    first_us INTEGER NOT NULL, last_us INTEGER NOT NULL,
    bytes INTEGER NOT NULL DEFAULT 0,
    sealed INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS packs_age ON packs(kind, last_us);
CREATE TABLE IF NOT EXISTS snapshots(
    id INTEGER PRIMARY KEY,
    uuid BLOB NOT NULL UNIQUE CHECK(length(uuid)=16),
    incident INTEGER NOT NULL REFERENCES incidents(id) ON DELETE CASCADE,
    camera TEXT NOT NULL, at_us INTEGER NOT NULL,
    media_type TEXT NOT NULL,
    boxes TEXT NOT NULL                  -- JSON array of {track_id, class, x, y, width, height} in 16-bit fractions
);
CREATE INDEX IF NOT EXISTS snapshots_by_incident ON snapshots(incident);
CREATE TABLE IF NOT EXISTS snapshot_images(
    snapshot INTEGER NOT NULL REFERENCES snapshots(id) ON DELETE CASCADE,
    width INTEGER NOT NULL, height INTEGER NOT NULL,
    pack INTEGER NOT NULL REFERENCES packs(id),
    offset INTEGER NOT NULL, length INTEGER NOT NULL,
    PRIMARY KEY(snapshot, width)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS snapshot_images_by_pack ON snapshot_images(pack);
CREATE TABLE IF NOT EXISTS previews(
    camera TEXT NOT NULL, at_us INTEGER NOT NULL,
    pack INTEGER NOT NULL REFERENCES packs(id) ON DELETE CASCADE,
    offset INTEGER NOT NULL, length INTEGER NOT NULL,
    width INTEGER NOT NULL, height INTEGER NOT NULL,
    media_type TEXT NOT NULL,
    PRIMARY KEY(camera, at_us)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS previews_by_pack ON previews(pack);
