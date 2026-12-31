-- Search in words and Find similar: the vectors of events' pictures. These two tables are an
-- addition and not a schema version: nothing else reads or changes for them, so a server from before them opens the store,
-- deletes events with their vectors (the cascade is SQLite's own), and leaves the rest alone. Every statement is safe to
-- run again.
CREATE TABLE IF NOT EXISTS search_models(
    id INTEGER PRIMARY KEY,
    package TEXT NOT NULL UNIQUE,        -- package_sha256 of the search package: vectors of two can't be compared
    complete INTEGER NOT NULL DEFAULT 0  -- 1 once every event had been gone through with it
);
CREATE TABLE IF NOT EXISTS search_vectors(
    incident INTEGER NOT NULL REFERENCES incidents(id) ON DELETE CASCADE,
    model INTEGER NOT NULL,              -- search_models.id
    part INTEGER NOT NULL,               -- 0 the subject crop or whole picture, 1 and on the objects' own cuts
    snapshot INTEGER NOT NULL,           -- snapshots.id of the picture it was made from
    norm INTEGER NOT NULL,               -- the sum of the squares of v's numbers
    v BLOB NOT NULL,                     -- signed bytes; empty when the picture could not be read
    PRIMARY KEY(incident, model, part)
) WITHOUT ROWID;
