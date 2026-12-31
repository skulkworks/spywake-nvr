//! What goes to online storage: an event is listed there while it still goes on, and its files one by one, each before it is
//! sent. After a break the list says which the store never confirmed, so the same stretch is sent under the same name.
use super::*;
use crate::online::{Check, Stored};

/// What a file of an event is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// The event's data.
    Details,
    /// Its best picture.
    Picture,
    /// What was seen, cut out.
    CloseUp,
    /// A stretch of the small video.
    Small,
    /// A stretch of the full video.
    Full,
}

impl Kind {
    const ALL: [Kind; 5] = [
        Kind::Details,
        Kind::Picture,
        Kind::CloseUp,
        Kind::Small,
        Kind::Full,
    ];
    /// What its files are called, before their number.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Details => "details",
            Kind::Picture => "picture",
            Kind::CloseUp => "close-up",
            Kind::Small => "small",
            Kind::Full => "full",
        }
    }
}

/// A file that is listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// Its row.
    pub id: i64,
    /// What it is.
    pub kind: Kind,
    /// Its number among those of its kind, from 1.
    pub n: u32,
    /// Its name in the event's folder.
    pub name: String,
    /// The stretch of video in it.
    pub start_us: i64,
    /// Exclusive.
    pub end_us: i64,
    /// Where the event's video begins.
    pub zero_us: i64,
    /// Which picture it is.
    pub tag: String,
    /// The store has it, or it is `lost`.
    pub stored: bool,
    /// It was gone from here before the store had it.
    pub lost: bool,
}

/// A file about to be listed; it gets the next number of its kind.
#[derive(Clone, Debug, Default)]
pub struct NewPart {
    /// What comes after the number in its name, like `.mp4`.
    pub ending: String,
    /// See [`Part`].
    pub start_us: i64,
    /// See [`Part`].
    pub end_us: i64,
    /// See [`Part`].
    pub zero_us: i64,
    /// See [`Part`].
    pub tag: String,
}

/// An event on its way to online storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sending {
    /// The copy. Its folder is given once it has one.
    pub copy: Copy,
    /// The event was still going on when last looked at.
    pub open: bool,
    /// 1 once its first data are listed, 2 once the last are.
    pub data: u8,
    /// The whole small video is listed.
    pub small: bool,
    /// The whole full video is.
    pub full: bool,
}

const SENDING: &str =
    "SELECT c.id,c.event,c.camera,c.start_us,c.end_us,c.folder,c.bytes,o.open,o.data,o.small,o.full
     FROM copies c JOIN online o ON o.copy=c.id
     WHERE c.place=?1 AND c.state IN ('waiting','copying')";

fn sending(row: &Row<'_>) -> Result<Sending> {
    Ok(Sending {
        copy: copy(row)?,
        open: row.get(7)?,
        data: row.get(8)?,
        small: row.get(9)?,
        full: row.get(10)?,
    })
}

const PART: &str = "SELECT id,kind,n,name,start_us,end_us,zero_us,tag,stored_us IS NOT NULL,stored_us IS 0 FROM parts";

fn part(row: &Row<'_>) -> Result<Part> {
    let kind: String = row.get(1)?;
    Ok(Part {
        id: row.get(0)?,
        kind: Kind::ALL
            .into_iter()
            .find(|k| k.name() == kind)
            .unwrap_or(Kind::Details),
        n: row.get(2)?,
        name: row.get(3)?,
        start_us: row.get(4)?,
        end_us: row.get(5)?,
        zero_us: row.get(6)?,
        tag: row.get(7)?,
        stored: row.get(8)?,
        lost: row.get(9)?,
    })
}

/// Counts a copy as stored once its last data are listed and nothing listed is still to be sent.
fn finished(db: &Connection, copy: i64, now_us: i64) -> Result<bool> {
    let n = db.execute(
        "UPDATE copies SET state='stored',changed_us=?1,tries=0,
             bytes=(SELECT coalesce(sum(size),0) FROM parts WHERE copy=?2)
         WHERE id=?2 AND state IN ('waiting','copying')
           AND EXISTS(SELECT 1 FROM online WHERE copy=?2 AND data=2)
           AND NOT EXISTS(SELECT 1 FROM parts WHERE copy=?2 AND stored_us IS NULL)",
        params![now_us, copy],
    )?;
    Ok(n > 0)
}

impl Queue {
    /// Adds events the place doesn't have a row for, each with whether it still goes on. Returns how many were new.
    pub fn add_online(
        &mut self,
        place: &str,
        events: &[(Event, bool)],
        now_us: i64,
    ) -> Result<usize> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut added = 0;
        for (e, open) in events {
            let new: Option<i64> = tx
                .prepare_cached(
                    "INSERT OR IGNORE INTO copies(place,event,camera,start_us,end_us,state,queued_us,changed_us)
                     VALUES(?1,?2,?3,?4,?5,'waiting',?6,?6) RETURNING id",
                )?
                .query_row(
                    params![place, e.id, e.camera, e.start_us, e.end_us, now_us],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = new {
                tx.execute(
                    "INSERT INTO online(copy,open) VALUES(?,?)",
                    params![id, open],
                )?;
                added += 1;
            }
        }
        // The clock its copies age by needs a row for the place.
        tx.execute(
            "INSERT OR IGNORE INTO places(place,parent,name,on_system) VALUES(?,'','',0)",
            [place],
        )?;
        tx.commit()?;
        Ok(added)
    }

    /// The events still going on when last looked at.
    pub fn going_on(&self, place: &str) -> Result<Vec<Sending>> {
        self.db
            .prepare_cached(&format!("{SENDING} AND o.open ORDER BY c.start_us DESC"))?
            .query_map([place], sending)?
            .collect()
    }

    /// The events whose data or video isn't all listed, that aren't put off and that `may` go now: those going on first,
    /// then the newest.
    pub fn unlisted(
        &self,
        place: &str,
        kind: Kind,
        now_us: i64,
        may: impl Fn(&Sending) -> bool,
    ) -> Result<Vec<Sending>> {
        let which = match kind {
            Kind::Small => "NOT o.small",
            Kind::Full => "NOT o.full",
            // The last data say that the copy is whole: they go once the store has every part of its video.
            _ => {
                "(o.data=0 OR (o.data=1 AND NOT o.open AND o.small AND o.full AND NOT EXISTS(
                    SELECT 1 FROM parts p WHERE p.copy=c.id AND p.stored_us IS NULL AND p.kind IN ('small','full'))))"
            }
        };
        self.db
            .prepare_cached(&format!(
                "{SENDING} AND c.next_us<=?2 AND {which} ORDER BY o.open DESC,c.start_us DESC,c.id DESC"
            ))?
            .query_map(params![place, now_us], sending)?
            .filter(|s| s.as_ref().map_or(true, &may))
            .take(64)
            .collect()
    }

    /// The files that are listed and the store hasn't confirmed, the newest events first. `large` for full video, or for
    /// everything else, the smallest things first.
    pub fn unsent(&self, place: &str, large: bool, now_us: i64) -> Result<Vec<(i64, Part)>> {
        self.db
            .prepare_cached(
                "SELECT p.id,p.kind,p.n,p.name,p.start_us,p.end_us,p.zero_us,p.tag,0,0,p.copy
                 FROM parts p JOIN copies c ON c.id=p.copy JOIN online o ON o.copy=c.id
                 WHERE p.stored_us IS NULL AND c.place=?1 AND c.next_us<=?3 AND (p.kind='full')=?2
                   AND c.state IN ('waiting','copying')
                 ORDER BY p.kind='small',o.open DESC,c.start_us DESC,p.n LIMIT 64",
            )?
            .query_map(params![place, large, now_us], |r| {
                Ok((r.get(10)?, part(r)?))
            })?
            .collect()
    }

    /// An event on its way.
    pub fn sending(&self, place: &str, copy: i64) -> Result<Option<Sending>> {
        self.db
            .prepare_cached(&format!("{SENDING} AND c.id=?2"))?
            .query_row(params![place, copy], sending)
            .optional()
    }

    /// An event's files, in order.
    pub fn parts(&self, copy: i64) -> Result<Vec<Part>> {
        self.db
            .prepare_cached(&format!("{PART} WHERE copy=? ORDER BY kind,n"))?
            .query_map([copy], part)?
            .collect()
    }

    /// Lists a file before it is sent, and gives the event its folder with its first.
    pub fn list(
        &mut self,
        copy: i64,
        folder: &str,
        kind: Kind,
        new: &NewPart,
        now_us: i64,
    ) -> Result<Part> {
        let tx = self.db.transaction()?;
        let n: u32 = tx.query_row(
            "SELECT coalesce(max(n),0)+1 FROM parts WHERE copy=? AND kind=?",
            params![copy, kind.name()],
            |r| r.get(0),
        )?;
        let name = match kind {
            Kind::Small | Kind::Full => format!("{}-{n:02}{}", kind.name(), new.ending),
            _ => format!("{}-{n}{}", kind.name(), new.ending),
        };
        let id = tx.query_row(
            "INSERT INTO parts(copy,kind,n,name,start_us,end_us,zero_us,tag) VALUES(?,?,?,?,?,?,?,?) RETURNING id",
            params![copy, kind.name(), n, name, new.start_us, new.end_us, new.zero_us, new.tag],
            |r| r.get(0),
        )?;
        tx.execute(
            "UPDATE copies SET state='copying',folder=coalesce(folder,?),
                 changed_us=CASE WHEN state='copying' THEN changed_us ELSE ? END WHERE id=?",
            params![folder, now_us, copy],
        )?;
        tx.commit()?;
        Ok(Part {
            id,
            kind,
            n,
            name,
            start_us: new.start_us,
            end_us: new.end_us,
            zero_us: new.zero_us,
            tag: new.tag.clone(),
            stored: false,
            lost: false,
        })
    }

    /// Takes a picture off the list that is gone from here. Returns whether the event's copy is whole without it.
    pub fn unlist(&mut self, copy: i64, part: i64, now_us: i64) -> Result<bool> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM parts WHERE id=? AND stored_us IS NULL", [part])?;
        let whole = finished(&tx, copy, now_us)?;
        tx.commit()?;
        Ok(whole)
    }

    /// A listed stretch of video is gone from here. It stays on the list as lost: the copy is never called complete.
    pub fn lost(&self, part: i64) -> Result<()> {
        self.db
            .prepare_cached("UPDATE parts SET stored_us=0 WHERE id=? AND stored_us IS NULL")?
            .execute([part])?;
        Ok(())
    }

    /// The event is gone from here before all of it was sent. What the store has of its video is a copy of part of it;
    /// without any it was missed.
    pub fn cut_short(&mut self, copy: i64, now_us: i64) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute(
            "DELETE FROM parts WHERE copy=? AND stored_us IS NULL",
            [copy],
        )?;
        let some: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM parts WHERE copy=? AND stored_us>0 AND kind IN ('small','full'))",
            [copy],
            |r| r.get(0),
        )?;
        if some {
            // The last data, which never went.
            tx.execute(
                "INSERT INTO parts(copy,kind,n,name,stored_us)
                 SELECT ?1,'details',coalesce(max(n),0)+1,'',0 FROM parts WHERE copy=?1 AND kind='details'",
                [copy],
            )?;
            tx.execute("UPDATE online SET data=2 WHERE copy=?", [copy])?;
            finished(&tx, copy, now_us)?;
        } else {
            tx.execute(
                "UPDATE copies SET state='missed',changed_us=? WHERE id=?",
                [now_us, copy],
            )?;
        }
        tx.commit()
    }

    /// Everything of `kind` is listed; for data, the first (1) or the last (2).
    pub fn listed(&self, copy: i64, kind: Kind, to: u8) -> Result<()> {
        let column = match kind {
            Kind::Small => "small",
            Kind::Full => "full",
            _ => "data",
        };
        self.db
            .prepare_cached(&format!("UPDATE online SET {column}=? WHERE copy=?"))?
            .execute(params![to, copy])?;
        Ok(())
    }

    /// The event has ended.
    pub fn ended(&mut self, copy: i64, end_us: i64) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("UPDATE copies SET end_us=? WHERE id=?", [end_us, copy])?;
        tx.execute("UPDATE online SET open=0 WHERE copy=?", [copy])?;
        tx.commit()
    }

    /// The store has confirmed a file. Returns whether that was the event's last: then its copy is whole.
    pub fn confirmed(&mut self, part: i64, stored: &Stored, now_us: i64) -> Result<bool> {
        let tx = self.db.transaction()?;
        let name = stored.object.rsplit('/').next().unwrap_or_default();
        let name = name.trim_end_matches(".age");
        let copy: Option<i64> = tx
            .query_row(
                "UPDATE parts SET stored_us=?,name=?,size=?,sha256=?,locked_until_us=? WHERE id=? RETURNING copy",
                params![
                    now_us,
                    name,
                    signed(stored.size),
                    stored.sha256.as_ref().map(<[u8; 32]>::as_slice),
                    stored.locked_until_us,
                    part
                ],
                |r| r.get(0),
            )
            .optional()?;
        let Some(copy) = copy else {
            return Ok(false);
        };
        let whole = finished(&tx, copy, now_us)?;
        tx.commit()?;
        Ok(whole)
    }

    /// An event that can't be read here for now is put off. What is listed of it stays.
    pub fn put_off_online(&mut self, copy: i64, now_us: i64) -> Result<()> {
        let tries: u32 = self.db.query_row(
            "UPDATE copies SET tries=min(tries+1,30) WHERE id=? RETURNING tries",
            [copy],
            |r| r.get(0),
        )?;
        let next = now_us + crate::place::pause(tries).as_micros() as i64;
        self.db
            .execute("UPDATE copies SET next_us=? WHERE id=?", [next, copy])?;
        Ok(())
    }

    /// Takes an event out: it is gone from here, or not wanted any more.
    pub fn drop_sending(&self, copy: i64) -> Result<()> {
        self.db
            .prepare_cached("DELETE FROM copies WHERE id=? AND state IN ('waiting','copying')")?
            .execute([copy])?;
        Ok(())
    }

    /// The bucket's own rule deletes copies from before `before_us`: they don't count any more. The server deletes nothing
    /// there itself.
    pub fn expired(&mut self, place: &str, before_us: i64, now_us: i64) -> Result<usize> {
        let tx = self.db.transaction()?;
        tx.execute(
            "DELETE FROM parts WHERE copy IN (SELECT id FROM copies WHERE place=? AND state='stored' AND start_us<?)",
            params![place, before_us],
        )?;
        let n = tx.execute(
            "UPDATE copies SET state='cleared',changed_us=?3,folder=NULL,bytes=0,early=0
             WHERE place=?1 AND state='stored' AND start_us<?2",
            params![place, before_us, now_us],
        )?;
        tx.commit()?;
        Ok(n)
    }

    /// How many copies there have a file the store didn't lock.
    pub fn unlocked(&self, place: &str) -> Result<u64> {
        self.db
            .prepare_cached(
                "SELECT count(*) FROM copies c WHERE place=? AND state='stored'
                 AND EXISTS(SELECT 1 FROM parts p WHERE p.copy=c.id AND p.locked_until_us IS NULL)",
            )?
            .query_row([place], |r| r.get(0))
            .map(unsigned)
    }

    /// What trying out the place's store showed, if it was this one with this key: `tried`.
    pub fn checked(&self, place: &str, tried: &str) -> Result<Option<Check>> {
        let found: Option<String> = self
            .db
            .prepare_cached("SELECT lock FROM stores WHERE place=? AND tried=?")?
            .query_row([place, tried], |r| r.get(0))
            .optional()?;
        Ok(found.and_then(|text| serde_json::from_str(&text).ok()))
    }

    /// What was last found of the place's store.
    pub fn found(&self, place: &str) -> Result<Option<Check>> {
        let found: Option<String> = self
            .db
            .prepare_cached("SELECT lock FROM stores WHERE place=?")?
            .query_row([place], |r| r.get(0))
            .optional()?;
        Ok(found.and_then(|text| serde_json::from_str(&text).ok()))
    }

    /// Keeps what trying out the store showed.
    pub fn set_checked(&self, place: &str, tried: &str, check: &Check, now_us: i64) -> Result<()> {
        let text = serde_json::to_string(check)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))?;
        self.db.execute(
            "INSERT INTO stores VALUES(?1,?2,?3,?4)
             ON CONFLICT(place) DO UPDATE SET tried=?2,lock=?3,checked_us=?4",
            params![place, tried, text, now_us],
        )?;
        Ok(())
    }

    /// The half of the owner's newest key that locks, and when it was made.
    pub fn key(&self) -> Result<Option<(String, i64)>> {
        self.db
            .prepare_cached("SELECT locks_to,made_us FROM keys ORDER BY id DESC LIMIT 1")?
            .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
    }

    /// Locks with another key from now on.
    pub fn set_key(&self, locks_to: &str, made_us: i64) -> Result<()> {
        self.db.execute(
            "INSERT INTO keys(locks_to,made_us) VALUES(?,?)",
            params![locks_to, made_us],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: &str, start_us: i64) -> Event {
        Event {
            id: id.into(),
            camera: "gate".into(),
            start_us,
            end_us: start_us + 1,
        }
    }
    fn stored(name: &str) -> Stored {
        Stored {
            object: format!("events/a/{name}.age"),
            size: 10,
            sha256: Some([1; 32]),
            locked_until_us: None,
            lock_refusal: None,
        }
    }

    #[test]
    fn a_list_from_step_1_is_taken_on_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("backup.sqlite");
        // What the server before this one left: its tables, a copy on a disk and one that waits.
        let old = Connection::open(&path).unwrap();
        old.execute_batch(
            "CREATE TABLE places(place TEXT PRIMARY KEY,mark TEXT UNIQUE,parent TEXT NOT NULL,name TEXT NOT NULL,
                 on_system INTEGER NOT NULL,clock_us INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE copies(id INTEGER PRIMARY KEY,place TEXT NOT NULL,event TEXT NOT NULL,camera TEXT NOT NULL,
                 start_us INTEGER NOT NULL,end_us INTEGER NOT NULL,
                 state TEXT NOT NULL CHECK(state IN ('waiting','copying','stored','missed','cleared')),
                 queued_us INTEGER NOT NULL,changed_us INTEGER NOT NULL,next_us INTEGER NOT NULL DEFAULT 0,
                 tries INTEGER NOT NULL DEFAULT 0,folder TEXT,bytes INTEGER NOT NULL DEFAULT 0,
                 early INTEGER NOT NULL DEFAULT 0,UNIQUE(place, event));
             CREATE TABLE files(copy INTEGER NOT NULL REFERENCES copies(id) ON DELETE CASCADE,name TEXT NOT NULL,
                 size INTEGER NOT NULL,sha256 BLOB NOT NULL CHECK(length(sha256)=32),stored_us INTEGER NOT NULL,
                 PRIMARY KEY(copy, name)) WITHOUT ROWID;
             INSERT INTO places VALUES('disk','m','/Volumes/A','Copies',0,5);
             INSERT INTO copies(place,event,camera,start_us,end_us,state,queued_us,changed_us,bytes)
                 VALUES('disk','one','gate',1,2,'stored',1,1,7),('disk','two','gate',3,4,'waiting',1,1,0);
             PRAGMA user_version=1;",
        )
        .unwrap();
        drop(old);
        for _ in 0..2 {
            let mut queue = Queue::open(&path).unwrap();
            let figures = queue.figures("disk", 10).unwrap();
            assert_eq!(
                (figures.stored, figures.stored_bytes, figures.waiting),
                (1, 7, 1)
            );
            assert_eq!(queue.made("disk").unwrap().unwrap().mark, "m");
            queue
                .add_online("cloud", &[(event("one", 1), true)], 5)
                .unwrap();
            assert_eq!(queue.going_on("cloud").unwrap().len(), 1);
            assert!(queue.going_on("disk").unwrap().is_empty());
        }
    }

    #[test]
    fn what_goes_on_is_first_and_a_copy_counts_once_the_store_has_all_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = Queue::open(&dir.path().join("backup.sqlite")).unwrap();
        let events = [(event("old", 1), true), (event("new", 9), false)];
        assert_eq!(queue.add_online("cloud", &events, 5).unwrap(), 2);
        assert_eq!(queue.add_online("cloud", &events, 5).unwrap(), 0);
        let order: Vec<_> = queue.unlisted("cloud", Kind::Small, 10, |_| true).unwrap();
        let order: Vec<_> = order.iter().map(|s| s.copy.event.id.as_str()).collect();
        assert_eq!(order, ["old", "new"]);

        let id = queue.going_on("cloud").unwrap()[0].copy.id;
        let new = |ending: &str| NewPart {
            ending: ending.into(),
            ..Default::default()
        };
        let small = queue
            .list(id, "events/a", Kind::Small, &new(".mp4"), 6)
            .unwrap();
        let full = queue
            .list(id, "events/a", Kind::Full, &new(".mp4"), 6)
            .unwrap();
        assert_eq!(
            (small.name.as_str(), full.name.as_str()),
            ("small-01.mp4", "full-01.mp4")
        );
        let last = queue
            .list(id, "events/a", Kind::Details, &new(".json"), 6)
            .unwrap();
        queue.listed(id, Kind::Small, 1).unwrap();
        queue.listed(id, Kind::Full, 1).unwrap();
        // The process was stopped here: these three are sent again, the large one by itself.
        let unsent = |queue: &Queue, large| -> Vec<String> {
            let unsent = queue.unsent("cloud", large, 10).unwrap();
            unsent.into_iter().map(|(_, p)| p.name).collect()
        };
        assert_eq!(unsent(&queue, false), ["details-1.json", "small-01.mp4"]);
        assert_eq!(unsent(&queue, true), ["full-01.mp4"]);

        for part in [&small, &full] {
            assert!(!queue.confirmed(part.id, &stored(&part.name), 7).unwrap());
        }
        assert!(!queue.confirmed(last.id, &stored(&last.name), 7).unwrap());
        assert_eq!(queue.figures("cloud", 10).unwrap().stored, 0);
        queue.ended(id, 5).unwrap();
        let last = queue
            .list(id, "events/a", Kind::Details, &new(".json"), 8)
            .unwrap();
        queue.listed(id, Kind::Details, 2).unwrap();
        assert!(queue.confirmed(last.id, &stored(&last.name), 9).unwrap());
        let figures = queue.figures("cloud", 10).unwrap();
        assert_eq!(
            (figures.stored, figures.stored_bytes, figures.waiting),
            (1, 40, 1)
        );
        assert_eq!(queue.unlocked("cloud").unwrap(), 1);

        assert_eq!(figures.partial, 0);
        assert_eq!(queue.expired("cloud", 5, 11).unwrap(), 1);
        assert!(queue.parts(id).unwrap().is_empty());
        assert_eq!(queue.figures("cloud", 12).unwrap().stored, 0);
    }

    #[test]
    fn an_event_that_goes_from_here_is_settled_as_what_the_store_has_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = Queue::open(&dir.path().join("backup.sqlite")).unwrap();
        let events = ["picture", "part", "none"].map(|id| (event(id, 1), false));
        queue.add_online("cloud", &events, 5).unwrap();
        let found = queue
            .unlisted("cloud", Kind::Details, 10, |_| true)
            .unwrap();
        let id = |name: &str| {
            let one = found.iter().find(|s| s.copy.event.id == name).unwrap();
            one.copy.id
        };
        let list = |queue: &mut Queue, id, kind| {
            let new = NewPart::default();
            queue.list(id, "events/a", kind, &new, 6).unwrap()
        };

        // The last data are away, and the picture that was still to go was deleted: nothing is left to wait for.
        let video = list(&mut queue, id("picture"), Kind::Small);
        let picture = list(&mut queue, id("picture"), Kind::Picture);
        let last = list(&mut queue, id("picture"), Kind::Details);
        queue.listed(id("picture"), Kind::Details, 2).unwrap();
        for part in [&video, &last] {
            assert!(!queue.confirmed(part.id, &stored("a"), 7).unwrap());
        }
        assert!(queue.unlist(id("picture"), picture.id, 8).unwrap());

        // The event is deleted with one part of its video away, and with only its first data.
        let video = list(&mut queue, id("part"), Kind::Small);
        queue.confirmed(video.id, &stored("a"), 7).unwrap();
        list(&mut queue, id("part"), Kind::Full);
        let data = list(&mut queue, id("none"), Kind::Details);
        queue.confirmed(data.id, &stored("a"), 7).unwrap();
        for name in ["part", "none"] {
            queue.cut_short(id(name), 8).unwrap();
        }
        let f = queue.figures("cloud", 10).unwrap();
        assert_eq!((f.stored, f.partial, f.missed, f.waiting), (2, 1, 1, 0));
    }
}
