-- Schema 10: how long the longest closed incident of a kind lasted, read from the end of an index: what bounds a search
-- for the incidents that overlap a time (`overlap_floor` in query.rs).
CREATE INDEX IF NOT EXISTS incidents_length ON incidents(kind, end_us - start_us) WHERE end_us IS NOT NULL;
