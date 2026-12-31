//! What reached an area drawn on a camera's picture, and when.
//!
//! It is worked out from what is stored of each event, at the time it is asked: the tracks of an object event by the rule
//! of a zone ([`sw_track::report::zone_entered`]), so an area and a zone with the same outline give the same events; the
//! grid of a plain motion event, with the moment from the record of movement ([`crate::movement`]); the box of a left or
//! taken object. The camera's own events don't say where.
use crate::movement::{cells_in, first_moved, squares_of};
use crate::{SampleRow, StoreError, decode_chunk};
use rusqlite::{Connection, OptionalExtension};
use std::collections::HashMap;
use sw_geom::{CellMask, Polygon, Rect, Us, dequantise};
use sw_track::report::{ReportSettings, ZoneRule, zone_entered};
use uuid::Uuid;

/// An area drawn on a camera's picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Area {
    /// The outline as a zone for everything.
    zone: ZoneRule,
    /// The motion cells (80×45) it takes, as masks and zones take them.
    cells: CellMask,
    /// The squares of the movement grid (20×12) it reaches into.
    pub(crate) squares: CellMask,
}

impl Area {
    /// The area inside `outline`.
    pub fn new(outline: Polygon) -> Area {
        let cells = cells_in(&outline);
        Area {
            squares: squares_of(&cells),
            cells,
            zone: ZoneRule {
                id: Uuid::nil(),
                polygon: outline,
                classes: Vec::new(),
            },
        }
    }

    /// Whether any part of `rect` is in one of the area's cells.
    fn touches(&self, rect: Rect) -> bool {
        let mut there = CellMask::empty(self.cells.cols(), self.cells.rows());
        there.add_rect(rect);
        shares(&there, &self.cells)
    }
}

/// Whether two masks of one size have a cell in common.
fn shares(a: &CellMask, b: &CellMask) -> bool {
    let (a, b) = (a.to_bytes(), b.to_bytes());
    a.iter().zip(&b).any(|(a, b)| a & b != 0)
}

/// Finds when events reached an area, in one read.
pub(crate) struct Reached<'a> {
    conn: &'a Connection,
    area: &'a Area,
    classes: &'a [u16],
    settings: ReportSettings,
    /// When each track looked at so far entered the area: one that goes on for hours is in many events.
    tracks: HashMap<i64, Option<Us>>,
}

impl<'a> Reached<'a> {
    /// For events of which a track of `classes` has to have been there, or any track when it is empty.
    pub(crate) fn new(conn: &'a Connection, area: &'a Area, classes: &'a [u16]) -> Reached<'a> {
        Reached {
            conn,
            area,
            classes,
            settings: ReportSettings::default(),
            tracks: HashMap::new(),
        }
    }

    /// The first moment of the event with row `incident` at which something reached the area; `None` when nothing did.
    pub(crate) fn at(&mut self, incident: i64) -> Result<Option<Us>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT i.kind, i.camera, i.start_us, i.end_us, i.activity_start_us, i.activity_end_us, i.motion_grid,
                    lo.x, lo.y, lo.w, lo.h
             FROM incidents i LEFT JOIN incident_left_objects lo ON lo.incident = i.id WHERE i.id = ?1",
        )?;
        let mut rows = stmt.query([incident])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let kind: String = row.get(0)?;
        let active: Us = row.get(4)?;
        match kind.as_str() {
            "object" => {
                let end_us = row.get::<_, Option<Us>>(3)?.unwrap_or(Us::MAX);
                Ok(self.object(incident, end_us)?.map(|at| at.max(active)))
            }
            "motion" => {
                let grid: Option<Vec<u8>> = row.get(6)?;
                let (cols, rows) = (self.area.squares.cols(), self.area.squares.rows());
                let grid = grid.and_then(|g| CellMask::from_bytes(cols, rows, &g).ok());
                if !grid.is_some_and(|g| shares(&g, &self.area.squares)) {
                    return Ok(None);
                }
                let camera: String = row.get(1)?;
                let moved =
                    first_moved(self.conn, &camera, active, row.get(5)?, &self.area.squares)?;
                // From before the record, or a second it lost: the event's start.
                Ok(Some(match moved {
                    Some(at) => at.max(active),
                    None => row.get(2)?,
                }))
            }
            "left_object" | "object_removed" => {
                let Some(x) = row.get::<_, Option<f32>>(7)? else {
                    return Ok(None);
                };
                let region = Rect {
                    x,
                    y: row.get(8)?,
                    w: row.get(9)?,
                    h: row.get(10)?,
                };
                Ok(self.area.touches(region).then_some(active))
            }
            _ => Ok(None),
        }
    }

    /// When the first of an object event's tracks entered the area, as its zones have it: before the event too, when
    /// the track was there already, but not after its end.
    fn object(&mut self, incident: i64, end_us: Us) -> Result<Option<Us>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT t.id, t.class FROM incident_tracks it JOIN tracks t ON t.id = it.track WHERE it.incident = ?1",
        )?;
        let mut rows = stmt.query([incident])?;
        let mut first: Option<Us> = None;
        while let Some(row) = rows.next()? {
            let (track, class): (i64, u16) = (row.get(0)?, row.get(1)?);
            if !self.classes.is_empty() && !sw_geom::list_covers_class(self.classes, class) {
                continue;
            }
            let entered = match self.tracks.get(&track) {
                Some(entered) => *entered,
                None => {
                    let entered = self.track(track, class)?;
                    self.tracks.insert(track, entered);
                    entered
                }
            };
            let entered = entered.filter(|&at| at <= end_us);
            first = first.into_iter().chain(entered).min();
        }
        Ok(first)
    }

    /// When a track entered the area, from its stored samples. A damaged chunk is passed over.
    fn track(&self, track: i64, class: u16) -> Result<Option<Us>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT start_us, count, data FROM sample_chunks WHERE track = ?1 ORDER BY start_us",
        )?;
        let mut rows = stmt.query([track])?;
        let mut failed = None;
        // A chunk at a time, no further than the one it entered in.
        let boxes = std::iter::from_fn(|| match next_chunk(&mut rows) {
            Ok(chunk) => chunk,
            Err(e) => {
                failed = Some(e);
                None
            }
        })
        .flatten()
        .map(|s| (s.at_us, rect(&s)));
        let entered = zone_entered(class, boxes, &self.area.zone, &self.settings);
        failed.map_or(Ok(entered), Err)
    }
}

fn next_chunk(rows: &mut rusqlite::Rows<'_>) -> Result<Option<Vec<SampleRow>>, StoreError> {
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let count = crate::query::read_chunk_count(row, 1)?;
    let data = row.get_ref(2)?.as_blob().map_err(rusqlite::Error::from)?;
    Ok(Some(
        decode_chunk(row.get(0)?, count, data).unwrap_or_default(),
    ))
}

fn rect(s: &SampleRow) -> Rect {
    Rect {
        x: dequantise(s.x),
        y: dequantise(s.y),
        w: dequantise(s.w),
        h: dequantise(s.h),
    }
}

/// The row of the event `id`, for [`Reached::at`].
pub(crate) fn row_of(conn: &Connection, id: Uuid) -> Result<Option<i64>, StoreError> {
    Ok(conn
        .prepare_cached("SELECT id FROM incidents WHERE uuid = ?1")?
        .query_row([id.as_bytes().as_slice()], |r| r.get(0))
        .optional()?)
}
