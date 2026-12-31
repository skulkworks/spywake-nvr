-- The running record of movement: where each camera's picture moved,
-- second by second. Like the search's tables (search.sql) it is an addition and not a schema version: nothing else reads or
-- changes for it, so a server from before it opens the store and leaves it alone. The statement is safe to run again.
CREATE TABLE IF NOT EXISTS movement(
    camera TEXT NOT NULL,
    minute_us INTEGER NOT NULL,          -- the minute's start
    seconds BLOB NOT NULL,               -- its seconds with movement, in order: the second (1 byte, 0 to 59) and its 20x12 grid (30 bytes)
    PRIMARY KEY(camera, minute_us)
);
