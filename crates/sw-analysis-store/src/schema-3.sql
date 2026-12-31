-- Schema 3: retention and camera removal. Every statement is safe to run again over its own result.
-- Retention's run cleanup finds a run's settings by run.
CREATE INDEX IF NOT EXISTS camera_settings_by_run ON camera_settings(run);
-- Cameras removed for good: no writer adds rows for one again; files_pending is set until its image directories are
-- gone. A development store made before files_pending had the table without it: its rows are
-- carried over with their files pending, so the cleanup runs once more and clears it.
CREATE TABLE IF NOT EXISTS removed_cameras(camera TEXT PRIMARY KEY) WITHOUT ROWID;
DROP TABLE IF EXISTS removed_cameras_3;
CREATE TABLE removed_cameras_3(camera TEXT PRIMARY KEY, files_pending INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
INSERT INTO removed_cameras_3(camera, files_pending) SELECT camera, 1 FROM removed_cameras;
DROP TABLE removed_cameras;
ALTER TABLE removed_cameras_3 RENAME TO removed_cameras;
-- The stored age floor: it grows only with the server's running time, and a pass's age cutoff for a camera with no
-- footage is the earlier of it and the wall clock less 31 days. A development build's age_floor
-- could hold a floor its older rule set at the start of the oldest analysis, however recent: it is dropped, so the floor
-- is seeded again by the current rule.
DROP TABLE IF EXISTS age_floor;
CREATE TABLE IF NOT EXISTS running_age_floor(singleton INTEGER PRIMARY KEY CHECK(singleton=1), floor_us INTEGER NOT NULL);
-- The store's identity: a random ID that the image directory's marker file, `.sw-images`, holds,
-- so the directory is the store's exactly when its marker holds this ID; and whether the store has ever held pictures
-- (a pack row, or a removed camera's files pending), set again by every pack append. A store that has held pictures and
-- whose directory does not hold its ID writes, deletes and repairs no image. A development store's
-- recorded marker tag (image_volume) becomes its ID, so its marked directory stays its own. `verified_once` is set when
-- the directory is first verified: only a store never verified may be marked from its packs.
CREATE TABLE IF NOT EXISTS image_volume(singleton INTEGER PRIMARY KEY CHECK(singleton=1), tag TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS store_identity(singleton INTEGER PRIMARY KEY CHECK(singleton=1), store_id TEXT NOT NULL, held_pictures INTEGER NOT NULL, verified_once INTEGER NOT NULL DEFAULT 0);
INSERT INTO store_identity(singleton, store_id, held_pictures)
SELECT 1,
       coalesce((SELECT tag FROM image_volume WHERE singleton = 1), lower(hex(randomblob(16)))),
       EXISTS(SELECT 1 FROM packs) OR EXISTS(SELECT 1 FROM removed_cameras WHERE files_pending = 1)
WHERE true
ON CONFLICT(singleton) DO UPDATE SET held_pictures = max(held_pictures, excluded.held_pictures);
DROP TABLE image_volume;
