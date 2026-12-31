use crate::packs::{remove_empty_pack_parents, try_resolve_pack_path};
use crate::{AnalysisStore, StoreError};
use rusqlite::{OptionalExtension, params};
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, Instant};
use sw_geom::Us;

/// The incidents of camera `?1` a retention pass deletes at floor `?2`: closed, and started and ended before the floor.
/// One condition for the pass ([`AnalysisStore::retain_turn`]) and the count of what a higher floor deletes
/// ([`crate::StoreReader::incidents_before_floor`]).
macro_rules! before_floor {
    () => {
        "camera = ?1 AND start_us < ?2 AND end_us IS NOT NULL AND end_us < ?2"
    };
}

/// Space and age limits applied by [`AnalysisStore::retain`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetentionLimits {
    /// Maximum total bytes kept across preview packs.
    pub preview_max_bytes: u64,
    /// Maximum age in microseconds kept for cameras with no recorded footage.
    pub analysis_max_age_us: Us,
    /// Free bytes measured on the index filesystem before the pass, if known.
    pub free_bytes: Option<u64>,
    /// Minimum free bytes target; oldest sealed preview packs are removed while free space plus
    /// bytes freed so far stays below this reserve.
    pub free_reserve_bytes: u64,
}

/// Counts of rows, packs and bytes removed by one [`AnalysisStore::retain`] pass.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RetentionReport {
    /// Incidents deleted.
    pub incidents: u64,
    /// Tracks deleted.
    pub tracks: u64,
    /// Preview rows deleted.
    pub previews: u64,
    /// Minutes of the record of movement deleted.
    pub movement: u64,
    /// Pack files and rows removed.
    pub packs_removed: u64,
    /// File bytes freed by unlinking packs.
    pub bytes_freed: u64,
    /// Unused analysis runs deleted.
    pub runs: u64,
    /// Pack rows whose stored path failed path validation and were skipped untouched.
    pub bad_rows: u64,
}

impl crate::StoreReader {
    /// How many of `camera`'s incidents a retention pass at floor `after` deletes that one at floor `before` leaves:
    /// those the analysis retention removes when the camera's earliest footage rises from `before` to `after`
    /// by the pass's own condition. Zero when `after` is not above `before`.
    pub fn incidents_before_floor(
        &self,
        camera: &str,
        before: Us,
        after: Us,
    ) -> Result<u64, StoreError> {
        if after <= before {
            return Ok(0);
        }
        // One read, so both counts are of the same rows.
        let tx = self.conn.unchecked_transaction()?;
        let (high, low) = {
            let mut count = tx.prepare_cached(concat!(
                "SELECT count(*) FROM incidents WHERE ",
                before_floor!()
            ))?;
            let mut at = |floor: Us| -> Result<u64, StoreError> {
                let n: i64 = count.query_row(params![camera, floor], |r| r.get(0))?;
                Ok(u64::try_from(n).unwrap_or(0))
            };
            (at(after)?, at(before)?)
        };
        tx.commit()?;
        // A floor deletes everything a lower one does, so the difference is what the higher one adds.
        Ok(high.saturating_sub(low))
    }
}

impl AnalysisStore {
    /// Fails with [`StoreError::ImageVolumeAway`] unless the image directory holds the store's marker now: read
    /// before each retention transaction opens (see [`commit_standing`]).
    fn still_present(&self) -> Result<(), StoreError> {
        if crate::volume::still_present(&self.conn, &self.image_root)? {
            Ok(())
        } else {
            Err(StoreError::ImageVolumeAway(self.image_root.clone()))
        }
    }
    /// The oldest time a retention pass compares against a floor: the earliest incident start, track end, preview,
    /// minute of movement or preview pack end; `None` when the store holds none of them. A floor at or before it removes nothing.
    pub fn oldest_us(&self) -> Result<Option<Us>, StoreError> {
        Ok(self.conn.query_row(
            "SELECT MIN(t) FROM (
                 SELECT MIN(start_us) AS t FROM incidents
                 UNION ALL SELECT MIN(last_us) FROM tracks
                 UNION ALL SELECT MIN(at_us) FROM previews
                 UNION ALL SELECT MIN(minute_us) FROM movement
                 UNION ALL SELECT MIN(last_us) FROM packs WHERE kind = 'preview')",
            [],
            |r| r.get(0),
        )?)
    }

    /// The stored age floor ([`set_age_floor`]), which the server grows only by its running time; a camera with no
    /// footage keeps its analysis from the earlier of it and the wall clock less the maximum age. `None` before one
    /// was stored.
    ///
    /// [`set_age_floor`]: AnalysisStore::set_age_floor
    pub fn age_floor(&self) -> Result<Option<Us>, StoreError> {
        Ok(self
            .conn
            .query_row(
                "SELECT floor_us FROM running_age_floor WHERE singleton = 1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Stores the age floor, which never moves back: a floor before the stored one leaves it as it is. Returns the
    /// floor stored.
    pub fn set_age_floor(&mut self, floor_us: Us) -> Result<Us, StoreError> {
        Ok(self.conn.query_row(
            "INSERT INTO running_age_floor(singleton, floor_us) VALUES (1, ?1)
             ON CONFLICT(singleton) DO UPDATE SET floor_us = MAX(floor_us, excluded.floor_us)
             RETURNING floor_us",
            [floor_us],
            |r| r.get(0),
        )?)
    }

    /// Runs the footage-following retention pass and enforces preview storage caps, to the end in one call: a
    /// [`RetainPass`] run with [`RetainBudget::UNLIMITED`] turns.
    ///
    /// `floor(camera)` is the camera's earliest retained footage, or `None` when it has none (in
    /// which case `now_us.saturating_sub(limits.analysis_max_age_us)` is used). Any pack row
    /// whose stored path fails path validation is skipped untouched and counted in
    /// [`RetentionReport::bad_rows`] so retention continues for all other packs and cameras.
    ///
    /// The `preview_max_bytes` cap holds for sealed preview packs: open (unsealed) packs are
    /// never removed, so total preview bytes can stay above `preview_max_bytes` (or free space
    /// below `free_reserve_bytes`) while open packs alone exceed it; they are removed on a later
    /// pass after sealing. If a sealed pack's file is already missing on disk, its database rows
    /// are still removed with `0` bytes added to `bytes_freed`. Any `camera_settings` rows
    /// belonging to an unreferenced ended run are deleted alongside that run; runs whose
    /// `ended_us` is null (live or replay) are never deleted.
    pub fn retain(
        &mut self,
        cameras: &[String],
        floor: &dyn Fn(&str) -> Option<Us>,
        now_us: Us,
        limits: RetentionLimits,
    ) -> Result<RetentionReport, StoreError> {
        let mut pass = self.retain_pass(cameras, floor, now_us, limits)?;
        while !self.retain_turn(&mut pass, RetainBudget::UNLIMITED)? {}
        Ok(pass.report)
    }

    /// Starts a retention pass that [`AnalysisStore::retain_turn`] runs a bounded part at a time, so a writer that
    /// owns the store can apply its queued writes between the parts. Reads each camera's floor now (as [`retain`]
    /// does); the pack rows' stored paths are checked by its first turns.
    ///
    /// [`retain`]: AnalysisStore::retain
    pub fn retain_pass(
        &self,
        cameras: &[String],
        floor: &dyn Fn(&str) -> Option<Us>,
        now_us: Us,
        limits: RetentionLimits,
    ) -> Result<RetainPass, StoreError> {
        let mut seen = HashSet::new();
        let mut floors = Vec::with_capacity(cameras.len());
        for camera in cameras {
            if seen.insert(camera.as_str()) {
                let f = floor(camera)
                    .unwrap_or_else(|| now_us.saturating_sub(limits.analysis_max_age_us));
                floors.push((camera.clone(), f));
            }
        }
        Ok(RetainPass {
            floors,
            limits,
            report: RetentionReport::default(),
            bad: HashSet::new(),
            step: Step::Paths,
            after: (i64::MIN, i64::MIN),
            turns: 0,
            measure: None,
            preview_bytes: None,
            turn_times: PhaseTimes::default(),
            pass_times: PhaseTimes::default(),
        })
    }

    /// Runs the next part of `pass`, at most `budget.rows` rows and `budget.packs` pack files, and as many steps as
    /// fit. Counted against the rows: each pack row whose path is checked,
    /// each candidate pack looked at, and every row a deletion promises, counted before it is made: an incident with
    /// its track, class and zone links, snapshots and their images; a track with its zones and sample chunks; a
    /// preview row; a pack with its preview rows and its own row; an ended run with its settings rows. A deletion whose
    /// rows do not fit in what is left of the budget waits for the next turn, except the first of a turn, so a single
    /// deletion larger than the whole budget still goes (alone in its turn). Returns whether the pass is finished. The steps are: the pack rows' stored paths
    /// checked (a bad one is skipped untouched from then on); then those of [`retain`], in its order: per camera its
    /// incidents, tracks, preview rows and minutes of movement before its floor, then its sealed preview packs before the floor; then the
    /// sealed snapshot packs nothing references; then the oldest sealed preview packs while over the cap or under the
    /// free-space reserve (the reserve counted with the bytes this pass has freed); then the ended runs nothing
    /// references. Each step commits its rows before it unlinks their files.
    ///
    /// [`retain`]: AnalysisStore::retain
    pub fn retain_turn(
        &mut self,
        pass: &mut RetainPass,
        budget: RetainBudget,
    ) -> Result<bool, StoreError> {
        Ok(self.retain_turn_standing(pass, budget, &Always)? == Turn::Finished)
    }

    /// [`retain_turn`], with each of the turn's transactions committed through `standing`: once the evidence the
    /// pass rests on no longer stands, the transaction in hand rolls back, nothing more is deleted and the turn
    /// returns [`Turn::Stale`]. The pass is then over; start a new one on fresh evidence.
    ///
    /// While the store is unverified ([`AnalysisStore::images_unverified`]: it has held pictures and its image
    /// directory does not hold its marker) the turn deletes nothing and fails with [`StoreError::ImageVolumeAway`]:
    /// the whole pass waits, incidents and tracks included, since an incident's deletion takes its snapshots' image
    /// rows with it and the pack rows are the evidence a returning volume is checked by.
    ///
    /// [`retain_turn`]: AnalysisStore::retain_turn
    pub fn retain_turn_standing(
        &mut self,
        pass: &mut RetainPass,
        budget: RetainBudget,
        standing: &dyn Standing,
    ) -> Result<Turn, StoreError> {
        if self.images_unverified()? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        pass.turns = pass.turns.saturating_add(1);
        pass.turn_times = PhaseTimes::default();
        let mut used = Used::default();
        loop {
            if pass.step == Step::Done {
                return Ok(Turn::Finished);
            }
            if used.rows >= budget.rows || used.packs >= budget.packs {
                return Ok(Turn::More);
            }
            let phase = pass.step.phase();
            let at = Instant::now();
            let ended = self.retain_step(pass, budget, &mut used, standing);
            pass.spent(phase, at.elapsed());
            if let Some(turn) = ended? {
                return Ok(turn);
            }
        }
    }

    /// One go at the pass's current step within what is left of the turn's budget; `Some` ends the turn.
    fn retain_step(
        &mut self,
        pass: &mut RetainPass,
        budget: RetainBudget,
        used: &mut Used,
        standing: &dyn Standing,
    ) -> Result<Option<Turn>, StoreError> {
        let room = budget.rows - used.rows;
        match pass.step {
            // Every pack row's stored path is validated before anything is removed, a turn's row budget at a time:
            // a bad one is skipped untouched by every later step.
            Step::Paths => {
                let checked: Vec<(i64, String)> = {
                    let mut stmt = self.conn.prepare(
                        "SELECT id, path FROM packs WHERE id > ?1 ORDER BY id ASC LIMIT ?2",
                    )?;
                    let found = stmt.query_map(params![pass.after.1, sql_limit(room)], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?;
                    found.collect::<Result<_, _>>()?
                };
                let n = checked.len() as u64;
                for (id, path) in checked {
                    pass.after.1 = id;
                    if try_resolve_pack_path(&self.image_root, &path)?.is_none() {
                        pass.bad.insert(id);
                        pass.report.bad_rows = pass.report.bad_rows.saturating_add(1);
                    }
                }
                used.rows = used.rows.saturating_add(n);
                if n < room {
                    pass.next(Step::Rows(0, Table::Incidents));
                }
            }
            // A camera's rows before its floor, as many a turn as their promised rows fit: each
            // row with every row its deletion cascades to (an incident's track, class and zone links, snapshots,
            // their images and subject crops, and its search vectors; a track's zones and sample chunks).
            Step::Rows(camera, table) => {
                let Some((name, f)) = pass.floors.get(camera).cloned() else {
                    pass.next(Step::PreviewPacks(0));
                    return Ok(None);
                };
                let (select, delete) = match table {
                    Table::Incidents => (
                        concat!(
                            "SELECT i.id, 1
                             + (SELECT COUNT(*) FROM incident_tracks WHERE incident = i.id)
                             + (SELECT COUNT(*) FROM incident_classes WHERE incident = i.id)
                             + (SELECT COUNT(*) FROM incident_zones WHERE incident = i.id)
                             + (SELECT COUNT(*) FROM snapshots WHERE incident = i.id)
                             + (SELECT COUNT(*) FROM snapshot_images WHERE snapshot IN
                                   (SELECT id FROM snapshots WHERE incident = i.id))
                             + (SELECT COUNT(*) FROM snapshot_subjects WHERE snapshot IN
                                   (SELECT id FROM snapshots WHERE incident = i.id))
                             + (SELECT COUNT(*) FROM search_vectors WHERE incident = i.id)
                         FROM incidents i
                         WHERE ",
                            before_floor!(),
                            " LIMIT ?3"
                        ),
                        "DELETE FROM incidents WHERE id = ?1",
                    ),
                    Table::Tracks => (
                        "SELECT t.id, 1
                             + (SELECT COUNT(*) FROM track_zones WHERE track = t.id)
                             + (SELECT COUNT(*) FROM sample_chunks WHERE track = t.id)
                         FROM tracks t
                         WHERE camera = ?1 AND end_us IS NOT NULL AND last_us < ?2
                           AND NOT EXISTS (SELECT 1 FROM incident_tracks it WHERE it.track = t.id)
                         LIMIT ?3",
                        "DELETE FROM tracks WHERE id = ?1",
                    ),
                    Table::Previews => (
                        "SELECT at_us, 1 FROM previews WHERE camera = ?1 AND at_us < ?2 LIMIT ?3",
                        "DELETE FROM previews WHERE camera = ?2 AND at_us = ?1",
                    ),
                    // A minute goes once all of it is before the floor.
                    Table::Movement => (
                        "SELECT minute_us, 1 FROM movement
                         WHERE camera = ?1 AND minute_us <= ?2 - 60000000 LIMIT ?3",
                        "DELETE FROM movement WHERE camera = ?2 AND minute_us = ?1",
                    ),
                };
                self.still_present()?;
                let tx = self.conn.transaction()?;
                let candidates: Vec<(i64, u64)> = {
                    let mut stmt = tx.prepare(select)?;
                    let found = stmt.query_map(params![name, f, sql_limit(room)], |r| {
                        Ok((r.get(0)?, u64::try_from(r.get::<_, i64>(1)?).unwrap_or(1)))
                    })?;
                    found.collect::<Result<_, _>>()?
                };
                let (take, charged) = fitting(&candidates, room, used.rows == 0);
                {
                    let mut stmt = tx.prepare(delete)?;
                    for (key, _) in &candidates[..take] {
                        if matches!(table, Table::Previews | Table::Movement) {
                            stmt.execute(params![key, name])?;
                        } else {
                            stmt.execute(params![key])?;
                        }
                    }
                }
                if !commit_standing(tx, standing)? {
                    return Ok(Some(pass.stale()));
                }
                used.rows = used.rows.saturating_add(charged);
                let count = match table {
                    Table::Incidents => &mut pass.report.incidents,
                    Table::Tracks => &mut pass.report.tracks,
                    Table::Previews => &mut pass.report.previews,
                    Table::Movement => &mut pass.report.movement,
                };
                *count = count.saturating_add(take as u64);
                if take < candidates.len() {
                    return Ok(Some(Turn::More));
                }
                if (candidates.len() as u64) < room {
                    pass.next(match table {
                        Table::Incidents => Step::Rows(camera, Table::Tracks),
                        Table::Tracks => Step::Rows(camera, Table::Previews),
                        Table::Previews => Step::Rows(camera, Table::Movement),
                        Table::Movement => Step::Rows(camera + 1, Table::Incidents),
                    });
                }
            }
            Step::PreviewPacks(camera) => {
                let Some((name, f)) = pass.floors.get(camera).cloned() else {
                    pass.next(Step::SnapshotPacks);
                    return Ok(None);
                };
                let due = self.packs_after(
                    "kind = 'preview' AND camera = ?3 AND sealed = 1 AND last_us < ?4",
                    pass.after,
                    (budget.packs - used.packs).min(room),
                    params![name, f],
                )?;
                if due.is_empty() {
                    pass.next(Step::PreviewPacks(camera + 1));
                    return Ok(None);
                }
                for (id, last_us, path, _) in due {
                    if let Some(turn) =
                        self.pack_due(pass, (last_us, id), &path, budget, used, standing)?
                    {
                        return Ok(Some(turn));
                    }
                }
            }
            Step::SnapshotPacks => {
                let due = self.packs_after(
                    "kind = 'snapshot' AND sealed = 1
                     AND NOT EXISTS (SELECT 1 FROM snapshot_images si WHERE si.pack = packs.id)
                     AND NOT EXISTS (SELECT 1 FROM snapshot_subjects sc WHERE sc.pack = packs.id)",
                    pass.after,
                    (budget.packs - used.packs).min(room),
                    params![],
                )?;
                if due.is_empty() {
                    pass.next(Step::Caps);
                    return Ok(None);
                }
                for (id, last_us, path, _) in due {
                    if let Some(turn) =
                        self.pack_due(pass, (last_us, id), &path, budget, used, standing)?
                    {
                        return Ok(Some(turn));
                    }
                }
            }
            Step::Caps => {
                // The preview packs' bytes are summed once, when the step starts, and less each pack it removes;
                // bytes the writer adds meanwhile count at the next pass.
                if pass.preview_bytes.is_none() {
                    let raw: i64 = self.conn.query_row(
                        "SELECT COALESCE(SUM(bytes), 0) FROM packs WHERE kind = 'preview'",
                        [],
                        |r| r.get(0),
                    )?;
                    pass.preview_bytes = Some(u64::try_from(raw).unwrap_or(0));
                }
                let due = self.packs_after(
                    "kind = 'preview' AND sealed = 1",
                    pass.after,
                    (budget.packs - used.packs).min(room),
                    params![],
                )?;
                if due.is_empty() {
                    pass.next(Step::Runs);
                    return Ok(None);
                }
                for (id, last_us, path, stored) in due {
                    if used.rows >= budget.rows {
                        break;
                    }
                    // A removal the reserve asks for rests on the free space measured just before it;
                    // the cap's needs no measurement.
                    let over_cap = pass.preview_bytes.unwrap_or(0) > pass.limits.preview_max_bytes;
                    if !over_cap && !pass.under_reserve() {
                        pass.next(Step::Runs);
                        break;
                    }
                    let removed = pass.report.packs_removed;
                    if let Some(turn) =
                        self.pack_due(pass, (last_us, id), &path, budget, used, standing)?
                    {
                        return Ok(Some(turn));
                    }
                    if pass.report.packs_removed > removed {
                        pass.preview_bytes = pass.preview_bytes.map(|t| t.saturating_sub(stored));
                    }
                }
            }
            // The ended runs nothing references, with their settings, as many a turn as their rows fit: each run
            // counts with its settings rows.
            Step::Runs => {
                self.still_present()?;
                let tx = self.conn.transaction()?;
                let unused_runs: Vec<(i64, u64)> = {
                    let mut stmt = tx.prepare(
                        "SELECT r.id, 1 + (SELECT COUNT(*) FROM camera_settings s WHERE s.run = r.id)
                         FROM runs r
                         WHERE r.ended_us IS NOT NULL AND r.id > ?1
                           AND NOT EXISTS (SELECT 1 FROM tracks t WHERE t.run = r.id)
                           AND NOT EXISTS (SELECT 1 FROM incidents i WHERE i.run = r.id)
                         ORDER BY r.id ASC LIMIT ?2",
                    )?;
                    let found = stmt.query_map(params![pass.after.1, sql_limit(room)], |r| {
                        Ok((r.get(0)?, u64::try_from(r.get::<_, i64>(1)?).unwrap_or(1)))
                    })?;
                    found.collect::<Result<Vec<_>, _>>()?
                };
                let (take, charged) = fitting(&unused_runs, room, used.rows == 0);
                {
                    let mut del_settings =
                        tx.prepare("DELETE FROM camera_settings WHERE run = ?1")?;
                    let mut del_run = tx.prepare("DELETE FROM runs WHERE id = ?1")?;
                    for (run_id, _) in &unused_runs[..take] {
                        del_settings.execute([run_id])?;
                        del_run.execute([run_id])?;
                    }
                }
                if !commit_standing(tx, standing)? {
                    return Ok(Some(pass.stale()));
                }
                pass.report.runs = pass.report.runs.saturating_add(take as u64);
                used.rows = used.rows.saturating_add(charged);
                if let Some((last, _)) = unused_runs[..take].last() {
                    pass.after.1 = *last;
                }
                if take < unused_runs.len() {
                    return Ok(Some(Turn::More));
                }
                if (unused_runs.len() as u64) < room {
                    pass.next(Step::Done);
                }
            }
            Step::Done => {}
        }
        Ok(None)
    }

    /// One candidate pack of a pack step, at `at` (its `(last_us, id)`): skipped when its stored path is bad (one row
    /// charged for looking at it), removed when its promised rows fit in the turn (its preview rows and its own row),
    /// or left for the next turn, which `Some(Turn::More)` ends.
    fn pack_due(
        &mut self,
        pass: &mut RetainPass,
        at: (i64, i64),
        path: &str,
        budget: RetainBudget,
        used: &mut Used,
        standing: &dyn Standing,
    ) -> Result<Option<Turn>, StoreError> {
        if used.rows >= budget.rows || used.packs >= budget.packs {
            return Ok(Some(Turn::More));
        }
        match self.remove_pack(
            pass,
            at.1,
            path,
            budget.rows - used.rows,
            used.rows == 0,
            standing,
        )? {
            Removed::Skipped => {
                pass.after = at;
                used.rows = used.rows.saturating_add(1);
            }
            Removed::Rows(rows) => {
                pass.after = at;
                used.packs += 1;
                used.rows = used.rows.saturating_add(rows);
            }
            Removed::Later => return Ok(Some(Turn::More)),
            Removed::Stale => return Ok(Some(pass.stale())),
        }
        Ok(None)
    }

    /// Up to `limit` packs matching `filter` (which numbers its own parameters from `?3`) after the cursor `after`,
    /// oldest first: `(id, last_us, path, bytes)`.
    fn packs_after(
        &self,
        filter: &str,
        after: (i64, i64),
        limit: u64,
        params: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<(i64, i64, String, u64)>, StoreError> {
        let sql = format!(
            "SELECT id, last_us, path, bytes FROM packs
             WHERE {filter} AND (last_us, id) > (?1, ?2)
             ORDER BY last_us ASC, id ASC LIMIT {}",
            sql_limit(limit)
        );
        let mut all: Vec<&dyn rusqlite::ToSql> = vec![&after.0, &after.1];
        all.extend_from_slice(params);
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(all.as_slice(), |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                u64::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
            ))
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Removes one pack: its preview rows and its row in one transaction committed through `standing`, then its
    /// file (only once the rows are gone). Left alone ([`Removed::Later`]) when those rows are more than `room`,
    /// unless the turn has charged nothing yet (`fresh`), so that every pass ends.
    fn remove_pack(
        &mut self,
        pass: &mut RetainPass,
        id: i64,
        path: &str,
        room: u64,
        fresh: bool,
        standing: &dyn Standing,
    ) -> Result<Removed, StoreError> {
        if pass.bad.contains(&id) {
            return Ok(Removed::Skipped);
        }
        let Some(abs_path) = try_resolve_pack_path(&self.image_root, path)? else {
            return Ok(Removed::Skipped);
        };
        self.still_present()?;
        let tx = self.conn.transaction()?;
        let previews: i64 =
            tx.query_row("SELECT COUNT(*) FROM previews WHERE pack = ?1", [id], |r| {
                r.get(0)
            })?;
        let promised = u64::try_from(previews).unwrap_or(0).saturating_add(1);
        if promised > room && !fresh {
            return Ok(Removed::Later);
        }
        let previews = tx.execute("DELETE FROM previews WHERE pack = ?1", [id])? as u64;
        tx.execute("DELETE FROM packs WHERE id = ?1", [id])?;
        if !commit_standing(tx, standing)? {
            return Ok(Removed::Stale);
        }
        // The rows are gone; the file goes only while the directory is still the store's, and is
        // otherwise left for the startup sweep.
        if !crate::volume::still_present(&self.conn, &self.image_root)? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        let freed = unlink_resolved_pack(&self.image_root, &abs_path)?;
        pass.report.previews = pass.report.previews.saturating_add(previews);
        pass.report.packs_removed = pass.report.packs_removed.saturating_add(1);
        pass.report.bytes_freed = pass.report.bytes_freed.saturating_add(freed);
        Ok(Removed::Rows(previews.saturating_add(1)))
    }
}

/// Of `candidates` (each with the rows its deletion promises), in order, how many fit in `room` rows and the rows
/// they charge: all that fit, and the first even when it alone does not if the turn has charged nothing yet (`fresh`),
/// so that every pass ends.
fn fitting(candidates: &[(i64, u64)], room: u64, fresh: bool) -> (usize, u64) {
    let (mut take, mut charged) = (0usize, 0u64);
    for (_, promised) in candidates {
        let next = charged.saturating_add(*promised);
        if next > room && !(fresh && take == 0) {
            break;
        }
        take += 1;
        charged = next;
    }
    (take, charged)
}

/// What a turn has used of its budget.
#[derive(Default)]
struct Used {
    rows: u64,
    packs: u64,
}

/// What a retention pass's deletions rest on, such as the footage floors and the storage evidence they were read
/// with. Every transaction of a turn run with [`AnalysisStore::retain_turn_standing`] commits through it.
pub trait Standing {
    /// Runs `commit` and returns its result while the evidence still stands, keeping it from changing until `commit`
    /// returns; returns `None` without running it once the evidence no longer stands.
    fn commit(
        &self,
        commit: &mut dyn FnMut() -> Result<(), StoreError>,
    ) -> Option<Result<(), StoreError>>;
}

/// Evidence that always stands: what [`AnalysisStore::retain_turn`] runs with.
pub struct Always;

impl Standing for Always {
    fn commit(
        &self,
        commit: &mut dyn FnMut() -> Result<(), StoreError>,
    ) -> Option<Result<(), StoreError>> {
        Some(commit())
    }
}

/// How a turn of [`AnalysisStore::retain_turn_standing`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// The pass has more to do.
    More,
    /// The pass is finished.
    Finished,
    /// The evidence no longer stood: the transaction in hand rolled back and the pass is over.
    Stale,
}

/// One pack's removal.
enum Removed {
    /// Its stored path failed validation: left alone.
    Skipped,
    /// Gone, with this many rows: its preview rows and its own.
    Rows(u64),
    /// Its rows are more than the turn has left: left for the next turn.
    Later,
    /// The evidence no longer stood: nothing was removed.
    Stale,
}

/// Commits `tx` through `standing`; rolls it back and returns `false` when the evidence no longer stands. The image
/// directory's marker is read right before the transaction opens ([`AnalysisStore::still_present`]),
/// outside `standing`'s hold, which is the engine's lock on the footage floors (a drive
/// that does not answer holds this thread, never the engine), and outside the transaction, so a drive that does not
/// answer holds no write lock that the pictures' writer waits on: a volume that went away since the turn began
/// fails the turn with [`StoreError::ImageVolumeAway`] before anything is deleted. One that goes between that read and
/// the commit loses nothing: the commit removes rows only, and each unlink after it reads the marker again.
fn commit_standing(
    tx: rusqlite::Transaction<'_>,
    standing: &dyn Standing,
) -> Result<bool, StoreError> {
    let mut tx = Some(tx);
    let committed = standing.commit(&mut || match tx.take() {
        Some(tx) => tx.commit().map_err(StoreError::from),
        None => Ok(()),
    });
    match committed {
        Some(result) => result.map(|()| true),
        // Dropping the transaction rolls it back.
        None => Ok(false),
    }
}

/// How much one [`AnalysisStore::retain_turn`] may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetainBudget {
    /// Incident, track, preview and movement rows deleted in one turn, and so at most in one transaction.
    pub rows: u64,
    /// Pack files removed in one turn.
    pub packs: u64,
}

impl RetainBudget {
    /// No bound: the whole pass in one turn.
    pub const UNLIMITED: RetainBudget = RetainBudget {
        rows: u64::MAX,
        packs: u64::MAX,
    };
}

/// A retention pass in progress ([`AnalysisStore::retain_pass`]).
#[derive(Debug)]
pub struct RetainPass {
    floors: Vec<(String, Us)>,
    limits: RetentionLimits,
    bad: HashSet<i64>,
    step: Step,
    /// Where the current pack step has got to: the last pack it looked at, by `(last_us, id)`.
    after: (i64, i64),
    report: RetentionReport,
    turns: u64,
    measure: Option<FreeSpace>,
    /// The preview packs' bytes, summed when the cap step starts and less each pack it removes.
    preview_bytes: Option<u64>,
    /// Time spent in each phase: in the turn last run, and over the pass.
    turn_times: PhaseTimes,
    pass_times: PhaseTimes,
}

/// Time a retention pass spent in each of its phases ([`RetainPass::turn_times`], [`RetainPass::pass_times`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PhaseTimes {
    /// Checking the pack rows' stored paths.
    pub paths: Duration,
    /// Deleting incident, track, preview and movement rows before the floors.
    pub rows: Duration,
    /// Removing preview packs before the floors.
    pub preview_packs: Duration,
    /// Removing snapshot packs nothing references.
    pub snapshot_packs: Duration,
    /// Removing preview packs for the cap and the free-space reserve.
    pub caps: Duration,
    /// Deleting ended runs nothing references, with their settings.
    pub runs: Duration,
}

impl PhaseTimes {
    /// The phase that took longest, by name, and its time.
    pub fn slowest(&self) -> (&'static str, Duration) {
        [
            ("paths", self.paths),
            ("rows", self.rows),
            ("preview packs", self.preview_packs),
            ("snapshot packs", self.snapshot_packs),
            ("caps", self.caps),
            ("runs", self.runs),
        ]
        .into_iter()
        .fold(
            ("none", Duration::ZERO),
            |a, b| if b.1 > a.1 { b } else { a },
        )
    }

    fn add(&mut self, phase: Phase, took: Duration) {
        let slot = match phase {
            Phase::Paths => &mut self.paths,
            Phase::Rows => &mut self.rows,
            Phase::PreviewPacks => &mut self.preview_packs,
            Phase::SnapshotPacks => &mut self.snapshot_packs,
            Phase::Caps => &mut self.caps,
            Phase::Runs => &mut self.runs,
        };
        *slot = slot.saturating_add(took);
    }
}

/// A retention pass's phases, one per kind of [`Step`].
#[derive(Clone, Copy, Debug)]
enum Phase {
    Paths,
    Rows,
    PreviewPacks,
    SnapshotPacks,
    Caps,
    Runs,
}

/// Measures the free bytes on the filesystem holding the image packs ([`RetainPass::measure_free_space`]).
struct FreeSpace(Box<dyn FnMut() -> Option<u64> + Send>);

impl std::fmt::Debug for FreeSpace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FreeSpace")
    }
}

impl RetainPass {
    /// Has the free-space reserve step measure the free bytes with `measure` before each removal it asks for, instead
    /// of using [`RetentionLimits::free_bytes`] from the pass's start, so space freed meanwhile by anything stops it as
    /// soon as the reserve is met. A measurement of `None` (the filesystem could not be measured)
    /// ends the step: the reserve removes nothing more in the pass (the step does not run again), and the preview cap
    /// has already been met, since the reserve is asked only then.
    pub fn measure_free_space(&mut self, measure: impl FnMut() -> Option<u64> + Send + 'static) {
        self.measure = Some(FreeSpace(Box::new(measure)));
    }

    /// Whether the free space is under the reserve now: measured afresh when the pass has a measurer, otherwise the
    /// pass's opening measurement plus what it has freed. `false` when it cannot be measured.
    fn under_reserve(&mut self) -> bool {
        if self.limits.free_reserve_bytes == 0 {
            return false;
        }
        let free = match self.measure.as_mut() {
            Some(measure) => (measure.0)(),
            None => self
                .limits
                .free_bytes
                .map(|free| free.saturating_add(self.report.bytes_freed)),
        };
        free.is_some_and(|free| free < self.limits.free_reserve_bytes)
    }

    /// What the pass has removed so far.
    pub fn report(&self) -> &RetentionReport {
        &self.report
    }

    /// The turns run so far.
    pub fn turns(&self) -> u64 {
        self.turns
    }

    /// Time spent in each phase in the turn last run.
    pub fn turn_times(&self) -> PhaseTimes {
        self.turn_times
    }

    /// Time spent in each phase over the pass so far.
    pub fn pass_times(&self) -> PhaseTimes {
        self.pass_times
    }

    fn spent(&mut self, phase: Phase, took: Duration) {
        self.turn_times.add(phase, took);
        self.pass_times.add(phase, took);
    }

    /// Ends the pass on stale evidence.
    fn stale(&mut self) -> Turn {
        self.step = Step::Done;
        Turn::Stale
    }

    fn next(&mut self, step: Step) {
        self.step = step;
        self.after = (i64::MIN, i64::MIN);
    }
}

impl Step {
    fn phase(self) -> Phase {
        match self {
            Step::Paths => Phase::Paths,
            Step::Rows(..) => Phase::Rows,
            Step::PreviewPacks(_) => Phase::PreviewPacks,
            Step::SnapshotPacks => Phase::SnapshotPacks,
            Step::Caps => Phase::Caps,
            Step::Runs | Step::Done => Phase::Runs,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Validating the pack rows' stored paths, by id.
    Paths,
    /// A camera's (by index) rows of one table.
    Rows(usize, Table),
    PreviewPacks(usize),
    SnapshotPacks,
    Caps,
    Runs,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Table {
    Incidents,
    Tracks,
    Previews,
    Movement,
}

fn sql_limit(limit: u64) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

fn unlink_resolved_pack(image_root: &Path, abs_path: &Path) -> Result<u64, StoreError> {
    #[cfg(feature = "test-fixtures")]
    crate::volume::write_stall();
    let freed = match fs::metadata(abs_path) {
        Ok(meta) => {
            let len = meta.len();
            fs::remove_file(abs_path)?;
            remove_empty_pack_parents(image_root, abs_path);
            len
        }
        Err(e) if e.kind() == ErrorKind::NotFound => 0,
        Err(e) => return Err(StoreError::Io(e)),
    };
    Ok(freed)
}
