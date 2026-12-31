-- Schema 4: a deleted camera's data kept while its footage is. Every statement is safe to run again over
-- its own result.
-- Cameras deleted from the configuration whose footage is still kept: no writer adds rows for one again, as for a
-- removed camera, and its rows stay (retention still trims them) until its footage expires and it is removed
-- (removed_cameras). The record stays after the removal.
CREATE TABLE IF NOT EXISTS retired_cameras(camera TEXT PRIMARY KEY) WITHOUT ROWID;
