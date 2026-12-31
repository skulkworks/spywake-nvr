-- Schema 8: left_object/object_removed fields and persisted watched-zone state.
CREATE TABLE IF NOT EXISTS incident_left_objects(
    incident INTEGER PRIMARY KEY REFERENCES incidents(id) ON DELETE CASCADE,
    x REAL, y REAL, w REAL, h REAL,
    with_person INTEGER CHECK(with_person IN (0, 1))
);

CREATE TABLE IF NOT EXISTS left_object_zones(
    camera TEXT NOT NULL,
    zone TEXT NOT NULL,
    config_hash BLOB NOT NULL CHECK(length(config_hash) = 32),
    updated_us INTEGER NOT NULL,
    state BLOB NOT NULL,
    PRIMARY KEY (camera, zone)
);
