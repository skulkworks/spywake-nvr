-- Look again: events found later, in video that was already kept. Like the search's
-- tables (search.sql) these are an addition and not a schema version. What was found is in the tables every event is in,
-- under runs of its own that have ended, so a server from before these tables shows it as any other event and deletes it
-- with its day, these rows with it (the cascades are SQLite's own). Every statement is safe to run again.
CREATE TABLE IF NOT EXISTS looks(
    id INTEGER PRIMARY KEY AUTOINCREMENT, -- never one again that a forgotten look had
    uuid BLOB NOT NULL UNIQUE CHECK(length(uuid)=16),
    doc TEXT NOT NULL                    -- the server's own notes: what is looked at, how far it is, its state (JSON)
);
CREATE TABLE IF NOT EXISTS look_runs(
    run INTEGER PRIMARY KEY REFERENCES runs(id) ON DELETE CASCADE,
    look INTEGER REFERENCES looks(id) ON DELETE SET NULL -- nobody's once its look is forgotten
);
CREATE TABLE IF NOT EXISTS found_later(
    incident INTEGER PRIMARY KEY REFERENCES incidents(id) ON DELETE CASCADE,
    look INTEGER REFERENCES looks(id) ON DELETE SET NULL, -- as above: then it stays for good
    at_us INTEGER NOT NULL               -- when it was added
);
CREATE INDEX IF NOT EXISTS found_later_by_look ON found_later(look);
-- Models a look again was offered for and turned down, or used for: it is offered once.
CREATE TABLE IF NOT EXISTS look_offers(model TEXT PRIMARY KEY) WITHOUT ROWID;
