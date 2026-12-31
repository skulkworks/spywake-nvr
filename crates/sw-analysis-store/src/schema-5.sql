-- Schema 5: whether a detector looked at an incident's pictures. 1 for every object incident and for a
-- motion incident a detector run looked at; 0 for a motion incident published while the detector was not running (no
-- model, a model that failed to load or to run, runs dropped under load); null for rows written before this version,
-- which are all kept as they were. Run once, inside the transaction that sets schema_version to 5 after reading it
-- below 5, so the column is never added twice.
ALTER TABLE incidents ADD COLUMN detector_ran INTEGER CHECK(detector_ran IN (0, 1));
