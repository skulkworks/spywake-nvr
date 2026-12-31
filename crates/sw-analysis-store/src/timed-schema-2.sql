-- Schema 2: how many stills each pack holds, kept as they come and go, so the totals per camera are read from the packs
-- and not by counting every still.
ALTER TABLE timed_packs ADD COLUMN stills INTEGER NOT NULL DEFAULT 0;
UPDATE timed_packs SET stills = (SELECT count(*) FROM timed_stills WHERE pack = timed_packs.id);
CREATE TRIGGER timed_still_added AFTER INSERT ON timed_stills BEGIN
    UPDATE timed_packs SET stills = stills + 1 WHERE id = NEW.pack;
END;
CREATE TRIGGER timed_still_removed AFTER DELETE ON timed_stills BEGIN
    UPDATE timed_packs SET stills = stills - 1 WHERE id = OLD.pack;
END;
