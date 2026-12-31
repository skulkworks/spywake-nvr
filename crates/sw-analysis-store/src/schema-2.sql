-- Schema 2: a snapshot's subject crop, one at most per snapshot, removed with it.
CREATE TABLE IF NOT EXISTS snapshot_subjects(
    snapshot INTEGER PRIMARY KEY REFERENCES snapshots(id) ON DELETE CASCADE,
    x REAL NOT NULL, y REAL NOT NULL, w REAL NOT NULL, h REAL NOT NULL,  -- the region, fractions of the analysis picture
    width INTEGER NOT NULL, height INTEGER NOT NULL,
    pack INTEGER NOT NULL REFERENCES packs(id),
    offset INTEGER NOT NULL, length INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS snapshot_subjects_by_pack ON snapshot_subjects(pack);
