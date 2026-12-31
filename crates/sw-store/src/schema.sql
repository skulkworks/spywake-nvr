CREATE TABLE IF NOT EXISTS formats(id INTEGER PRIMARY KEY, init BLOB NOT NULL UNIQUE);
CREATE TABLE IF NOT EXISTS segments (
    id INTEGER PRIMARY KEY,
    stream TEXT NOT NULL,
    path TEXT UNIQUE NOT NULL,
    wall INTEGER NOT NULL,
    rtp INTEGER NOT NULL,
    bytes INTEGER NOT NULL DEFAULT 0,
    clean INTEGER NOT NULL DEFAULT 0,
    end_us INTEGER,
    format_id INTEGER REFERENCES formats(id),
    incident INTEGER NOT NULL DEFAULT 0,
    priority INTEGER GENERATED ALWAYS AS
        (CASE WHEN incident THEN 2 WHEN substr(stream,-4)='/sub' THEN 1 ELSE 0 END) VIRTUAL
);
CREATE TABLE IF NOT EXISTS frames (
    segment INTEGER NOT NULL REFERENCES segments ON DELETE CASCADE,
    off INTEGER NOT NULL,
    size INTEGER NOT NULL,
    tick INTEGER NOT NULL,
    wall INTEGER NOT NULL,
    duration INTEGER NOT NULL,
    key INTEGER NOT NULL,
    seq INTEGER,
    byte_end INTEGER,
    PRIMARY KEY(segment,wall,off)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS missing_format ON segments(id) WHERE format_id IS NULL AND end_us IS NOT NULL;
CREATE INDEX IF NOT EXISTS frame_keys ON frames(segment,wall,off) WHERE key=1;
CREATE INDEX IF NOT EXISTS by_stream ON segments(stream,wall);
CREATE INDEX IF NOT EXISTS stream_newest_end ON segments(stream,end_us);
CREATE INDEX IF NOT EXISTS dirty_segments ON segments(clean) WHERE clean=0;
CREATE INDEX IF NOT EXISTS reclaim_order ON segments(priority,end_us) WHERE clean=1;
CREATE INDEX IF NOT EXISTS stream_reclaim ON segments(stream,priority,end_us) WHERE clean=1;
CREATE TABLE IF NOT EXISTS pending_floors(stream TEXT PRIMARY KEY,wall INTEGER) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS recovery(id INTEGER PRIMARY KEY CHECK(id=1),walk INTEGER NOT NULL);
INSERT OR IGNORE INTO recovery VALUES(1,1);
CREATE TABLE IF NOT EXISTS archive_identity(id INTEGER PRIMARY KEY CHECK(id=1),tag TEXT NOT NULL);
CREATE VIEW IF NOT EXISTS gaps AS
    WITH adjacent AS (
        SELECT stream,lag(end_us) OVER (PARTITION BY stream ORDER BY wall,id) AS gap_start,
               wall AS gap_end FROM segments WHERE end_us IS NOT NULL
    )
    SELECT stream,gap_start,gap_end FROM adjacent WHERE gap_end>gap_start+2000;
-- Recorded runs per stream (runs.rs). Retention deleting a run's first segment moves its start or removes the run, where
-- the trigger can prove that equals a rebuild; any other change marks the stream dirty from that segment time, and the
-- writer folds it before it commits.
CREATE TABLE IF NOT EXISTS runs(
    stream TEXT NOT NULL,
    start_us INTEGER NOT NULL,
    end_us INTEGER NOT NULL,
    recorded_us INTEGER NOT NULL,
    last_wall INTEGER NOT NULL,
    prev_end INTEGER NOT NULL,
    prev_recorded INTEGER NOT NULL,
    PRIMARY KEY(stream,start_us)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS run_streams(stream TEXT PRIMARY KEY,dirty_from INTEGER,rewrites INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS runs_insert AFTER INSERT ON segments WHEN NEW.end_us>NEW.wall BEGIN
    INSERT INTO run_streams(stream,dirty_from) VALUES(NEW.stream,NEW.wall)
        ON CONFLICT(stream) DO UPDATE SET dirty_from=min(coalesce(dirty_from,excluded.dirty_from),excluded.dirty_from);
END;
CREATE TRIGGER IF NOT EXISTS runs_update AFTER UPDATE OF wall,end_us ON segments
WHEN NEW.end_us>NEW.wall OR OLD.end_us>OLD.wall BEGIN
    INSERT INTO run_streams(stream,dirty_from) VALUES(NEW.stream,min(NEW.wall,OLD.wall))
        ON CONFLICT(stream) DO UPDATE SET dirty_from=min(coalesce(dirty_from,excluded.dirty_from),excluded.dirty_from);
END;
-- The fast path needs a clean stream up to the next segment (wall w), a stored run starting at the deleted segment and no
-- other segment at its wall. Then either the run was that segment alone and goes, or w follows it in the same run
-- without overlapping it, so only the start, the recorded time and the state before the newest wall change. The next
-- wall is found with ORDER BY and LIMIT, and `+end_us` keeps every lookup on by_stream: min(), or the stream_newest_end
-- index SQLite otherwise picks for `wall=? AND end_us>wall`, would read every later segment.
CREATE TRIGGER IF NOT EXISTS runs_delete AFTER DELETE ON segments WHEN OLD.end_us>OLD.wall BEGIN
    INSERT INTO run_streams(stream,dirty_from) SELECT OLD.stream,OLD.wall
        WHERE EXISTS(SELECT 1 FROM run_streams WHERE stream=OLD.stream AND dirty_from<=OLD.wall)
           OR EXISTS(SELECT 1 FROM segments WHERE stream=OLD.stream AND wall=OLD.wall AND +end_us>wall)
           OR NOT EXISTS(
               SELECT 1 FROM runs,(SELECT (SELECT wall FROM segments WHERE stream=OLD.stream AND wall>OLD.wall AND +end_us>wall ORDER BY wall LIMIT 1) AS w)
               WHERE stream=OLD.stream AND start_us=OLD.wall AND (last_wall=OLD.wall OR (
                   last_wall>=w AND w>=OLD.end_us AND w<=OLD.end_us+2000
                   AND NOT EXISTS(SELECT 1 FROM run_streams WHERE stream=OLD.stream AND dirty_from<=w)
                   AND NOT EXISTS(SELECT 1 FROM runs AS taken WHERE taken.stream=OLD.stream AND taken.start_us=w))))
        ON CONFLICT(stream) DO UPDATE SET dirty_from=min(coalesce(dirty_from,excluded.dirty_from),excluded.dirty_from);
    DELETE FROM runs WHERE stream=OLD.stream AND start_us=OLD.wall AND last_wall=OLD.wall
        AND NOT EXISTS(SELECT 1 FROM run_streams WHERE stream=OLD.stream AND dirty_from<=OLD.wall);
    UPDATE runs SET (start_us,recorded_us,prev_end,prev_recorded)=(
            SELECT w,runs.recorded_us-(OLD.end_us-OLD.wall),
                CASE WHEN runs.last_wall>w THEN runs.prev_end ELSE w END,
                CASE WHEN runs.last_wall>w THEN runs.prev_recorded-(OLD.end_us-OLD.wall) ELSE 0 END
            FROM (SELECT (SELECT wall FROM segments WHERE stream=OLD.stream AND wall>OLD.wall AND +end_us>wall ORDER BY wall LIMIT 1) AS w))
        WHERE stream=OLD.stream AND start_us=OLD.wall AND last_wall>OLD.wall
        AND NOT EXISTS(SELECT 1 FROM run_streams WHERE stream=OLD.stream AND dirty_from<=OLD.wall);
END;
