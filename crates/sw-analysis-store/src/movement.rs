//! The running record of movement: for each camera, which squares of the 20×12 grid (`MotionFrame::grid`) moved in each
//! second, whether it became an event or not.
//!
//! A row holds a minute: its seconds with movement, each with the squares that moved in any of its pictures. A second with
//! none isn't there, and a minute without one has no row. Every write is read into the row that is there, so a second is
//! whole however many writes it comes in, over a restart and after a clock that was set back too.
use crate::area::Reached;
use crate::query::matching_incidents;
use crate::{Area, IncidentQuery, StoreError, StoreReader};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeMap;
use sw_geom::{CellMask, Polygon, Us};

/// The table, made at every open that may change the database.
pub(crate) const MOVEMENT_SQL: &str = include_str!("movement.sql");
/// The grid's columns and rows (`sw_motion::BINS_W`, `BINS_H`).
const SQUARES: (u16, u16) = (20, 12);
/// The motion cells the grid is made of (`sw_motion::GRID_W`, `GRID_H`), and those along each side of a square: the last
/// row of squares is one cell tall, so [`CellMask::cell_rect`] doesn't say where a square is.
const CELLS: (u16, u16) = (80, 45);
const STEP: u16 = 4;
const GRID_BYTES: usize = 30;
const ENTRY_BYTES: usize = 1 + GRID_BYTES;
const SEC: Us = 1_000_000;
/// The span of a row.
const MINUTE_US: Us = 60 * SEC;
const DAY_US: Us = 1_440 * MINUTE_US;
/// The longest pause inside one [`Stretch`]: long enough that wind in a tree is one and not dozens.
pub const JOIN_US: Us = 30 * SEC;

/// The seconds of a minute with movement, by their number in it, and the squares that moved.
type Minute = BTreeMap<u8, [u8; GRID_BYTES]>;

fn encode(minute: &Minute) -> Vec<u8> {
    let mut out = Vec::with_capacity(minute.len() * ENTRY_BYTES);
    for (second, squares) in minute {
        out.push(*second);
        out.extend_from_slice(squares);
    }
    out
}

/// The entries of a stored minute, in order; [`StoreError::BadChunk`] when it is damaged.
fn entries(data: &[u8]) -> Result<&[[u8; ENTRY_BYTES]], StoreError> {
    let (entries, rest) = data.as_chunks::<ENTRY_BYTES>();
    let whole = rest.is_empty()
        && entries.iter().all(|e| e[0] < 60)
        && entries.windows(2).all(|w| w[0][0] < w[1][0]);
    whole.then_some(entries).ok_or(StoreError::BadChunk)
}

fn decode(data: &[u8]) -> Result<Minute, StoreError> {
    let split = |e: &[u8; ENTRY_BYTES]| {
        let mut squares = [0; GRID_BYTES];
        squares.copy_from_slice(&e[1..]);
        (e[0], squares)
    };
    Ok(entries(data)?.iter().map(split).collect())
}

fn bytes(squares: &CellMask) -> Result<[u8; GRID_BYTES], StoreError> {
    if (squares.cols(), squares.rows()) != SQUARES {
        return Err(StoreError::InvalidInput("movement is a grid of 20x12"));
    }
    <[u8; GRID_BYTES]>::try_from(squares.to_bytes())
        .map_err(|_| StoreError::InvalidInput("movement is a grid of 20x12"))
}

/// Adds the squares that moved at `at_us` to that second of `camera`. A row that is damaged is begun again.
pub(crate) fn add(
    conn: &Connection,
    camera: &str,
    at_us: Us,
    squares: &CellMask,
) -> Result<(), StoreError> {
    let moved = bytes(squares)?;
    if squares.count() == 0 {
        return Ok(());
    }
    let into = at_us.rem_euclid(MINUTE_US);
    let minute_us = at_us
        .checked_sub(into)
        .ok_or(StoreError::InvalidInput("movement at no time"))?;
    let stored: Option<Vec<u8>> = conn
        .prepare_cached("SELECT seconds FROM movement WHERE camera = ?1 AND minute_us = ?2")?
        .query_row(params![camera, minute_us], |r| r.get(0))
        .optional()?;
    let mut minute = stored
        .and_then(|data| decode(&data).ok())
        .unwrap_or_default();
    // Below 60, as `into` is less than a minute.
    let second = minute.entry((into / SEC) as u8).or_insert([0; GRID_BYTES]);
    for (there, new) in second.iter_mut().zip(moved) {
        *there |= new;
    }
    conn.prepare_cached(
        "INSERT INTO movement(camera, minute_us, seconds) VALUES (?1, ?2, ?3)
         ON CONFLICT(camera, minute_us) DO UPDATE SET seconds = excluded.seconds",
    )?
    .execute(params![camera, minute_us, encode(&minute)])?;
    Ok(())
}

impl StoreReader {
    /// The starts of the seconds from `from_us` to `to_us` (not included) in which something moved in any of `squares`,
    /// a 20×12 grid, on `camera`: the newest first, `limit` at most. A second counts when any part of it is in the span,
    /// so the last one returned is the `to_us` that goes on after it. A damaged minute is passed over.
    pub fn moved_seconds(
        &self,
        camera: &str,
        from_us: Us,
        to_us: Us,
        squares: &CellMask,
        limit: usize,
    ) -> Result<Vec<Us>, StoreError> {
        let wanted = bytes(squares)?;
        let mut found = Vec::new();
        let mut stmt = self.conn.prepare_cached(
            "SELECT minute_us, seconds FROM movement
             WHERE camera = ?1 AND minute_us > ?2 AND minute_us < ?3 ORDER BY minute_us DESC",
        )?;
        let mut rows = stmt.query(params![camera, from_us.saturating_sub(MINUTE_US), to_us])?;
        while found.len() < limit
            && let Some(row) = rows.next()?
        {
            let minute_us: Us = row.get(0)?;
            let data = row.get_ref(1)?.as_blob().map_err(rusqlite::Error::from)?;
            let seconds = entries(data).unwrap_or_default().iter().rev();
            found.extend(
                seconds
                    .filter(|e| moved_in(e, &wanted))
                    .map(|e| second_us(minute_us, e))
                    .filter(|&at| at < to_us && at.saturating_add(SEC) > from_us)
                    .take(limit - found.len()),
            );
        }
        Ok(found)
    }
}

/// The first moment from `from_us` to `to_us` (included) at which something moved in any of `squares` on `camera`, by the
/// second.
pub(crate) fn first_moved(
    conn: &Connection,
    camera: &str,
    from_us: Us,
    to_us: Us,
    squares: &CellMask,
) -> Result<Option<Us>, StoreError> {
    let wanted = bytes(squares)?;
    let mut stmt = conn.prepare_cached(
        "SELECT minute_us, seconds FROM movement
         WHERE camera = ?1 AND minute_us > ?2 AND minute_us <= ?3 ORDER BY minute_us",
    )?;
    let mut rows = stmt.query(params![camera, from_us.saturating_sub(MINUTE_US), to_us])?;
    while let Some(row) = rows.next()? {
        let minute_us: Us = row.get(0)?;
        let data = row.get_ref(1)?.as_blob().map_err(rusqlite::Error::from)?;
        let first = entries(data)
            .unwrap_or_default()
            .iter()
            .filter(|e| moved_in(e, &wanted))
            .map(|e| second_us(minute_us, e))
            .find(|&at| at <= to_us && at.saturating_add(SEC) > from_us);
        if first.is_some() {
            return Ok(first);
        }
    }
    Ok(None)
}

fn moved_in(entry: &[u8; ENTRY_BYTES], wanted: &[u8; GRID_BYTES]) -> bool {
    entry[1..].iter().zip(wanted).any(|(a, b)| a & b != 0)
}

fn second_us(minute_us: Us, entry: &[u8; ENTRY_BYTES]) -> Us {
    minute_us.saturating_add(Us::from(entry[0]) * SEC)
}

/// The motion cells (80×45) inside an outline drawn on the picture: those whose centre is in it, as masks and zones take
/// them. One too small to hold a centre takes the cells its box touches, so none comes to nothing.
pub(crate) fn cells_in(outline: &Polygon) -> CellMask {
    let mut cells = CellMask::empty(CELLS.0, CELLS.1);
    cells.add_polygon(outline);
    if cells.count() == 0 {
        cells.add_rect(outline.bounds());
    }
    cells
}

/// The squares of the 20×12 grid that hold any of `cells` (80×45).
pub(crate) fn squares_of(cells: &CellMask) -> CellMask {
    let mut squares = CellMask::empty(SQUARES.0, SQUARES.1);
    for y in 0..CELLS.1 {
        for x in (0..CELLS.0).filter(|&x| cells.get(x, y)) {
            squares.set(x / STEP, y / STEP, true);
        }
    }
    squares
}

/// The squares of the 20×12 grid that an outline drawn on the picture reaches into ([`cells_in`]).
pub fn squares_in(outline: &Polygon) -> CellMask {
    squares_of(&cells_in(outline))
}

/// A stretch of time in which something moved in an area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stretch {
    /// The start of its first second.
    pub start_us: Us,
    /// The end of its last second.
    pub end_us: Us,
    /// Whether it is within the events that reached the area: a stretch ends where they begin or end.
    pub in_event: bool,
}

impl StoreReader {
    /// The start of the oldest minute in `camera`'s record of movement: from then on, a time that isn't in it is one in
    /// which nothing moved, or the camera wasn't watched. `None` while there is no record.
    pub fn movement_from(&self, camera: &str) -> Result<Option<Us>, StoreError> {
        Ok(self.conn.query_row(
            "SELECT min(minute_us) FROM movement WHERE camera = ?1",
            [camera],
            |r| r.get(0),
        )?)
    }

    /// The stretches of time in which something moved in `area` on `camera`, of the seconds that start from `from_us` to
    /// `to_us` (not included): the newest first, `limit` at most, and whether there are more. Seconds no more than
    /// [`JOIN_US`] apart are one stretch, unless one is in an event that reached the area and the other isn't. The start
    /// of the last one returned is the `to_us` that goes on after it.
    pub fn movement(
        &self,
        camera: &str,
        area: &Area,
        from_us: Us,
        to_us: Us,
        limit: usize,
    ) -> Result<(Vec<Stretch>, bool), StoreError> {
        self.with_read_tx(|tx| {
            let wanted = bytes(&area.squares)?;
            let (oldest, newest): (Option<Us>, Option<Us>) = tx.query_row(
                "SELECT min(minute_us), max(minute_us) FROM movement WHERE camera = ?1",
                [camera],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let from_us = from_us.max(oldest.unwrap_or(Us::MAX));
            let mut until = to_us.min(newest.map_or(Us::MIN, |m| m.saturating_add(MINUTE_US)));
            let mut reached = Reached::new(tx, area, &[]);
            let mut stmt = tx.prepare_cached(
                "SELECT minute_us, seconds FROM movement
                 WHERE camera = ?1 AND minute_us > ?2 AND minute_us < ?3 ORDER BY minute_us DESC",
            )?;
            let mut found: Vec<Stretch> = Vec::new();
            // A day at a time, so that a page looks no further back than it has to.
            while until > from_us {
                let since = until.saturating_sub(DAY_US).max(from_us);
                let mut seconds: Vec<Us> = Vec::new();
                let mut rows =
                    stmt.query(params![camera, since.saturating_sub(MINUTE_US), until])?;
                while let Some(row) = rows.next()? {
                    let minute_us: Us = row.get(0)?;
                    let data = row.get_ref(1)?.as_blob().map_err(rusqlite::Error::from)?;
                    let entries = entries(data).unwrap_or_default().iter().rev();
                    seconds.extend(
                        entries
                            .filter(|e| moved_in(e, &wanted))
                            .map(|e| second_us(minute_us, e))
                            .filter(|&at| at >= since && at < until),
                    );
                }
                let events = match (seconds.last(), seconds.first()) {
                    (Some(&first), Some(&last)) => {
                        spans(tx, camera, first, last.saturating_add(SEC), &mut reached)?
                    }
                    _ => Vec::new(),
                };
                for at in seconds {
                    let end_us = at.saturating_add(SEC);
                    // Of the events that start before the second ends, the one that ends last.
                    let before = events.partition_point(|e| e.0 < end_us);
                    let in_event = before
                        .checked_sub(1)
                        .and_then(|n| events.get(n))
                        .is_some_and(|e| e.1 > at);
                    let full = found.len() >= limit;
                    match found.last_mut() {
                        Some(s)
                            if s.in_event == in_event
                                && s.start_us.saturating_sub(end_us) <= JOIN_US =>
                        {
                            s.start_us = at;
                        }
                        _ if full => return Ok((found, true)),
                        _ => found.push(Stretch {
                            start_us: at,
                            end_us,
                            in_event,
                        }),
                    }
                }
                until = since;
            }
            Ok((found, false))
        })
    }
}

/// The spans of `camera`'s events that reached the area and overlap `from_us` to `to_us`, by their start, each with the
/// latest end of those up to it.
fn spans(
    conn: &Connection,
    camera: &str,
    from_us: Us,
    to_us: Us,
    reached: &mut Reached<'_>,
) -> Result<Vec<(Us, Us)>, StoreError> {
    let query = IncidentQuery {
        cameras: vec![camera.to_owned()],
        start_us: Some(from_us),
        end_us: Some(to_us),
        ..IncidentQuery::default()
    };
    let mut span = conn.prepare_cached("SELECT start_us, end_us FROM incidents WHERE id = ?1")?;
    let mut spans = Vec::new();
    for id in matching_incidents(conn, &query)? {
        if reached.at(id)?.is_some() {
            spans.push(span.query_row([id], |r| {
                Ok((r.get(0)?, r.get::<_, Option<Us>>(1)?.unwrap_or(Us::MAX)))
            })?);
        }
    }
    spans.sort_unstable();
    let mut latest = Us::MIN;
    for span in &mut spans {
        latest = latest.max(span.1);
        span.1 = latest;
    }
    Ok(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_geom::Point;

    #[test]
    fn a_minute_reads_back_and_a_damaged_one_is_refused() {
        assert_eq!(encode(&Minute::new()), Vec::<u8>::new());
        assert_eq!(decode(&[]).unwrap(), Minute::new());
        let full: Minute = (0..60).map(|s| (s, [s + 1; GRID_BYTES])).collect();
        let data = encode(&full);
        // A camera that never stops moving: 1,860 bytes a minute, 2.68 MB a day.
        assert_eq!(data.len(), 1_860);
        assert_eq!(decode(&data).unwrap(), full);

        let cut = &data[..data.len() - 1];
        let mut late = data[..ENTRY_BYTES].to_vec();
        late[0] = 60;
        let twice = [&data[..ENTRY_BYTES], &data[..ENTRY_BYTES]].concat();
        for bad in [cut, &late, &twice] {
            assert!(matches!(decode(bad), Err(StoreError::BadChunk)));
        }
    }

    fn outline(x0: f32, y0: f32, x1: f32, y1: f32) -> Polygon {
        let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
        Polygon::new(corners.map(|(x, y)| Point { x, y }).to_vec()).unwrap()
    }

    fn set(mask: &CellMask) -> Vec<(u16, u16)> {
        (0..SQUARES.1)
            .flat_map(|r| (0..SQUARES.0).map(move |c| (c, r)))
            .filter(|&(c, r)| mask.get(c, r))
            .collect()
    }

    /// The last row of squares is a 45th of the picture tall and the others four 45ths, not a twelfth each.
    #[test]
    fn an_outline_takes_the_squares_it_reaches_into() {
        assert_eq!(squares_in(&outline(0.0, 0.0, 1.0, 1.0)).count(), 240);
        // Between 43.2 and 43.9 of 45 cells down: the row above the last, though it is in the last twelfth.
        assert_eq!(
            set(&squares_in(&outline(0.0, 0.96, 0.04, 0.976))),
            [(0, 10)]
        );
        assert_eq!(set(&squares_in(&outline(0.96, 0.98, 1.0, 1.0))), [(19, 11)]);
        // A sliver across the whole picture, between two rows of centres.
        let sliver = squares_in(&outline(0.0, 0.0, 1.0, 0.004));
        assert_eq!(set(&sliver), (0..20).map(|c| (c, 0)).collect::<Vec<_>>());
    }
}
