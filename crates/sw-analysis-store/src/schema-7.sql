-- Schema 7: replay options recorded on a replay run's row. Null for live runs and for runs created
-- before this version. Run once inside the transaction that sets schema_version to 7 after reading it below 7.
ALTER TABLE runs ADD COLUMN options TEXT;
