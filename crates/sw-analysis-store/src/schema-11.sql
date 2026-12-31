-- Schema 11: what a day needs to be worked out again from its tracks.
-- The detector run at which a track was first both confirmed and moved, and so could hold an event open; null on every
-- older row. `moved_us` may name an earlier sighting than the one that settled it.
ALTER TABLE tracks ADD COLUMN counted_us INTEGER;
-- When the server came back, and the newest time it had stored anything for before that (null when nothing was): no event
-- goes on across a restart.
CREATE TABLE IF NOT EXISTS restarts(started_us INTEGER PRIMARY KEY, last_us INTEGER);
