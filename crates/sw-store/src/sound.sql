-- Recorded sound: a file beside its segment for each format it came in, and its fragments of about a second. They are
-- tied to the segment by its path, not its row: a server that doesn't know them replaces rows, and deletes old ones.
CREATE TABLE IF NOT EXISTS sounds(
    id INTEGER PRIMARY KEY,
    stream TEXT NOT NULL,
    video TEXT NOT NULL,
    path TEXT UNIQUE NOT NULL,
    format_id INTEGER NOT NULL REFERENCES formats(id),
    wall INTEGER NOT NULL,
    end_us INTEGER NOT NULL,
    gap_us INTEGER NOT NULL DEFAULT 0,
    bytes INTEGER NOT NULL DEFAULT 0,
    clean INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS sounds_by_video ON sounds(video);
CREATE INDEX IF NOT EXISTS sounds_by_time ON sounds(stream,wall);
CREATE INDEX IF NOT EXISTS dirty_sounds ON sounds(clean) WHERE clean=0;
CREATE TABLE IF NOT EXISTS sound_blocks(
    id INTEGER PRIMARY KEY,
    sound INTEGER NOT NULL REFERENCES sounds ON DELETE CASCADE,
    wall INTEGER NOT NULL,
    end_us INTEGER NOT NULL,
    off INTEGER NOT NULL,
    blocks BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS sound_blocks_by_sound ON sound_blocks(sound);
