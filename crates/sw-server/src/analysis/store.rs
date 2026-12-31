//! The analysis store at start: open, check the packs, close what the last run left open, and end the matching
//! mirror entries after a server restart.
use anyhow::{Context, Result};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use sw_analysis::outputs::Mirror;
use sw_analysis_store::{AnalysisStore, Published, Recovered, StoreError, TrackRow};
use sw_api::{Id, Incident, TimeUs, Track};
use sw_control::AnalysisChange;
use sw_control::{Control, Credential};
use uuid::Uuid;

/// Opens the analysis store where the replay finds it too ([`crate::analysis_config::store_paths`]), with its pictures
/// in the data directory's folder, bringing an older schema up to date.
#[cfg(test)]
pub fn open(data: &Path) -> Result<AnalysisStore> {
    let (db, packs) = crate::analysis_config::store_paths(data);
    AnalysisStore::open(&db, &packs).context("opening the analysis store")
}

/// Opens the analysis store with its pictures at `images` ([`crate::analysis_config::images`]), bringing an older schema
/// up to date: the server calls this only while it holds `service.lock`. Nothing in the image directory is touched
/// while it opens: the first pack check, or the first picture, looks at it.
pub fn open_at(data: &Path, images: &sw_analysis_store::ImageRoot) -> Result<AnalysisStore> {
    let (db, _) = crate::analysis_config::store_paths(data);
    AnalysisStore::open_images(&db, images).context("opening the analysis store")
}

sw_serve::test_hooks! {
/// Test builds only: an image volume that does not answer, for as long as the file `SW_TEST_IMAGES_STALL` names exists
/// (the start, the status and the API must not wait for it). Called before the pack check's and the probe's look,
/// and before a retention pass measures the image volume. A release build has neither these hooks nor their calls.
pub fn stall_hook() {
    stall_while("SW_TEST_IMAGES_STALL");
}

/// Test builds only: the image directory's optional figures (the pictures' bytes, the space and the drive's identity)
/// held up, for as long as the file `SW_TEST_IMAGE_FIGURES_STALL` names exists (their look must
/// never hold the directory's health). Called before the figures' look counts the bytes.
pub fn figures_stall_hook() {
    stall_while("SW_TEST_IMAGE_FIGURES_STALL");
}

/// Test builds only: whether the image directory's figures' look fails, after its stall hook, while the file
/// `SW_TEST_IMAGE_FIGURES_FAIL` names exists (a failure after a hold past the probe's timeout).
pub fn figures_fail_hook() -> bool {
    std::env::var_os("SW_TEST_IMAGE_FIGURES_FAIL").is_some_and(|f| Path::new(&f).exists())
}

/// Test builds only: a pack check that does not end, for as long as the file `SW_TEST_REPAIR_STALL` names exists,
/// while the probe still answers (the diagnostics follow the probe, not the blocked check).
fn repair_stall_hook() {
    stall_while("SW_TEST_REPAIR_STALL");
}

/// Test builds only: whether the analysis thread holds off its passes, while the file
/// `SW_TEST_ANALYSIS_HOLD` names exists. The thread still takes the engine's offers, keeping the newest, and the stop;
/// once the file is gone, its next pass brings analysis to all of them at once.
pub fn held() -> bool {
    std::env::var_os("SW_TEST_ANALYSIS_HOLD").is_some_and(|hold| Path::new(&hold).exists())
}

/// While the file `var` names exists, waits until it is gone; with `SW_TEST_DRIVE_DELAY_MS` set, waits that long once
/// instead, a slow drive rather than a stuck one.
fn stall_while(var: &str) {
    if let Some(stall) = std::env::var_os(var) {
        let delay = std::env::var("SW_TEST_DRIVE_DELAY_MS")
            .ok()
            .and_then(|ms| ms.parse().ok())
            .map(std::time::Duration::from_millis);
        while Path::new(&stall).exists() {
            if let Some(delay) = delay {
                std::thread::sleep(delay);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}
}

/// Checks the packs (rows past the end of their file, missing files, unfinished writes past the last stored picture,
/// orphan files), logging what it removed. `false` when the check waits, changing nothing: the image directory is not
/// the one the store wrote its pictures to (its volume away), so a missing file there is no
/// evidence.
pub fn repair(store: &mut AnalysisStore) -> Result<bool> {
    sw_serve::test_hooks! {
        stall_hook();
        repair_stall_hook();
    }
    let r = match store.repair_packs() {
        Ok(r) => r,
        Err(StoreError::ImageVolumeAway(_)) => return Ok(false),
        Err(error) => return Err(error).context("checking analysis image packs"),
    };
    if [
        r.rows_past_end,
        r.missing_files,
        r.orphan_files,
        r.bad_rows,
        r.tail_bytes,
    ]
    .iter()
    .any(|n| *n > 0)
    {
        eprintln!(
            "analysis image packs checked: {} rows past the end of their file, {} missing files, {} orphan files and {} bad rows removed, {} bytes of unfinished writes cut",
            r.rows_past_end, r.missing_files, r.orphan_files, r.bad_rows, r.tail_bytes
        );
    }
    Ok(true)
}

/// Why the image directory waits, for the log and the analysis diagnostics: its volume not
/// mounted, or mounted but not verified as the store's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageWait {
    /// `not_mounted` or `not_verified` ([`sw_analysis_store::ImageDirectory::code`]).
    pub state: &'static str,
    /// One sentence for the owner.
    pub message: String,
}

/// The image directory's wait as last found: `None` while it is verified (or not yet looked at).
pub type ImageWaits = std::sync::Arc<std::sync::Mutex<Option<ImageWait>>>;

/// Why the image directory waits now; `None` when it is verified or cannot be read.
pub fn image_wait(store: &AnalysisStore) -> Option<ImageWait> {
    let state = store.image_directory_state().ok()?;
    let volume = store.image_volume().ok()?;
    state.explain(volume.root()).map(|message| ImageWait {
        state: state.code(),
        message,
    })
}

/// Records the image directory's wait in `waits`; `true` when it changed (so the caller logs it).
pub fn note_image_wait(waits: &ImageWaits, wait: Option<ImageWait>) -> bool {
    let mut slot = waits.lock().unwrap_or_else(|e| e.into_inner());
    if *slot == wait {
        return false;
    }
    *slot = wait;
    true
}

/// The outputs' mirror: publishes on the control database, then wakes the open `/v0/events` sockets, which otherwise
/// sleep until something else grows the journal.
pub struct WakingMirror {
    /// The control connection the outputs publish on.
    pub control: Control,
    /// The server's recorder handle, whose journal signal the event sockets wait on.
    pub recorder: sw_serve::Recorder,
    /// Test builds only ([`sw_serve::TEST_HOOKS`]): the data directory's `fixture-publish-hold`. See
    /// [`WakingMirror::hold`].
    pub hold: Option<std::path::PathBuf>,
}

impl WakingMirror {
    /// Test builds hold a publication that ends a track or an incident while `fixture-publish-hold` exists, before it
    /// reaches the control database. A held publication writes `fixture-publish-held`, which is deleted only once a
    /// publication with ends has been applied successfully (the held one, or its retry after a failure), so a test
    /// knows when the hold was reached and when the publication went through. Each successful publication's ended
    /// track and incident IDs are appended, a line each, to `fixture-publish-ends`, so a test knows that a named end
    /// was processed.
    fn hold(&self, ends: &[&str]) {
        let Some(hold) = self
            .hold
            .as_ref()
            .filter(|p| sw_serve::TEST_HOOKS && p.exists())
        else {
            return;
        };
        if ends.is_empty() {
            return;
        }
        let _ = std::fs::write(hold.with_file_name("fixture-publish-held"), b"");
        while hold.exists() {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    /// After a successful publication with ends: the held marker goes and the ends are recorded. Test builds only.
    fn processed(&self, ends: &[&str]) {
        let Some(hold) = self.hold.as_ref().filter(|_| sw_serve::TEST_HOOKS) else {
            return;
        };
        if ends.is_empty() {
            return;
        }
        let _ = std::fs::remove_file(hold.with_file_name("fixture-publish-held"));
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(hold.with_file_name("fixture-publish-ends"))
        {
            let _ = file.write_all(format!("{}\n", ends.join("\n")).as_bytes());
        }
    }
}

impl Mirror for WakingMirror {
    fn publish(&mut self, changes: Vec<AnalysisChange>) -> Result<(), sw_control::Error> {
        let ends: Vec<String> = if sw_serve::TEST_HOOKS && self.hold.is_some() {
            changes
                .iter()
                .filter_map(|c| match c {
                    AnalysisChange::TrackEnd { id, .. }
                    | AnalysisChange::IncidentEnd { id, .. } => Some(id.as_str().to_owned()),
                    _ => None,
                })
                .collect()
        } else {
            Vec::new()
        };
        let ends: Vec<&str> = ends.iter().map(String::as_str).collect();
        self.hold(&ends);
        Mirror::publish(&mut self.control, changes)?;
        // Only once the publication went through: a failed one leaves the marker for its retry.
        self.processed(&ends);
        self.recorder.journal_grew();
        Ok(())
    }
}

/// Closes every track and incident the last run left open (`server_restart`, incidents at their activity end plus
/// the camera's post-roll from `post_roll`), then ends every active mirror entry in one control transaction, the
/// recovered tracks with the values the store gave them and every incident the store holds as the store holds it
/// now. What the mirror already published is a floor: an incident whose end it published closes as that end
/// says, and one still active keeps at least the activity end it published.
/// The event sockets are woken once the mirror's entries are ended.
pub fn recover(
    store: &mut AnalysisStore,
    control: &mut Control,
    recorder: &sw_serve::Recorder,
    post_roll: &BTreeMap<String, i64>,
    default_post_roll: i64,
) -> Result<()> {
    // What clients were already told, a floor recovery never goes below: the active entries, and the
    // published end of each incident the store has open while its entry is gone (the writer's close never committed).
    let (_, active) = control
        .read(Credential::Owner, "unix", |a| a.active_analysis())
        .context("reading the analysis mirror entries left by the last run")?;
    let open = store
        .open_incidents()
        .context("reading the incidents left open by the last run")?;
    let gone: Vec<(Id, Id)> = open
        .iter()
        .filter_map(|(uuid, camera)| {
            let id = Id::try_from(uuid.hyphenated().to_string()).ok()?;
            let camera = Id::try_from(camera.clone()).ok()?;
            (!active.iter().any(|(a, _)| *a == id)).then_some((camera, id))
        })
        .collect();
    let mut published = HashMap::new();
    for (id, incident) in &active {
        // Only for the same camera and id as the store's open row.
        if let Ok(uuid) = Uuid::parse_str(id.as_str())
            && open
                .iter()
                .any(|(u, camera)| *u == uuid && camera == incident.camera_id.as_str())
        {
            published.insert(
                uuid,
                Published::Active {
                    activity_end_us: i64::from(incident.activity_end_us),
                },
            );
        }
    }
    if !gone.is_empty() {
        let ends = control
            .read(Credential::Owner, "unix", |a| {
                a.published_incident_ends(&gone)
            })
            .context("reading the ends published for the incidents left open by the last run")?;
        for (id, end) in ends {
            let (Ok(uuid), Some(end_us)) = (Uuid::parse_str(id.as_str()), end.end_us) else {
                continue;
            };
            published.insert(
                uuid,
                Published::Ended {
                    snapshot: end
                        .snapshot
                        .and_then(|s| Uuid::parse_str(s.id.as_str()).ok()),
                    activity_end_us: i64::from(end.activity_end_us),
                    end_us: i64::from(end_us),
                },
            );
        }
    }
    let recovered = store
        .recover_published(
            &|camera| post_roll.get(camera).copied().unwrap_or(default_post_roll),
            &published,
        )
        .context("closing the analysis left open by the last run")?;
    if !recovered.tracks.is_empty() || !recovered.incidents.is_empty() {
        eprintln!(
            "closed {} tracks and {} incidents left open by the last run",
            recovered.tracks.len(),
            recovered.incidents.len()
        );
    }
    // Every incident the mirror still has active, as the list and its GET give it now: closed by the recovery just
    // now, or by the writer before a crash that came before the mirror's end was published.
    let reader = store.reader().context("reading the analysis store")?;
    let mut stored = BTreeMap::new();
    for (id, _) in &active {
        let Ok(uuid) = Uuid::parse_str(id.as_str()) else {
            continue;
        };
        if let Some(record) = reader
            .incident(uuid)
            .context("reading the incidents the mirror has active")?
        {
            stored.insert(id.clone(), sw_serve::incident_to_api(&record).incident);
        }
    }
    control
        .authorized(Credential::Owner, "unix", |a| {
            let (tracks, incidents) = a.active_analysis()?;
            let (tracks, incidents) = terminal(&recovered, &stored, tracks, incidents);
            a.reconcile_analysis(tracks, incidents)
        })
        .context("ending the analysis mirror entries left by the last run")?;
    recorder.journal_grew();
    Ok(())
}

/// Active or terminal mirror entries by id.
type Entries<T> = Vec<(Id, T)>;

/// The active entries with their terminal values from the store. A track the store closed takes every field its row
/// holds (the row is the newer: the mirror may have missed the writer's last batch), and what the row does not hold
/// stays the mirror's (its zones, model and links). An incident whose row the store holds ends as `stored` gives it,
/// the value `GET /incidents/{id}` and the list give, so the three name the same snapshot; its row names the
/// snapshot as the store holds it, never as the mirror last had it. The reconcile ends every other entry itself.
fn terminal(
    recovered: &Recovered,
    stored: &BTreeMap<Id, Incident>,
    tracks: Entries<Track>,
    incidents: Entries<Incident>,
) -> (Entries<Track>, Entries<Incident>) {
    let time = |us: i64| TimeUs::try_from(us).ok();
    // `None` stays `None`; a time that does not convert drops the entry (the reconcile then ends it itself).
    let maybe = |us: Option<i64>| match us {
        None => Some(None),
        Some(us) => time(us).map(Some),
    };
    let rows: BTreeMap<String, &TrackRow> = recovered
        .tracks
        .iter()
        .map(|r| (r.uuid.to_string(), r))
        .collect();
    let tracks = tracks
        .into_iter()
        .filter_map(|(id, mut track)| {
            let row = rows.get(id.as_str())?;
            track.class = row.class;
            track.start_us = time(row.start_us)?;
            track.last_us = time(row.last_us)?;
            track.end_us = Some(time(row.end_us?)?);
            track.end_reason = row.end_reason.clone();
            track.confirmed_us = maybe(row.confirmed_us)?;
            track.moved_us = maybe(row.moved_us)?;
            track.stationary_since_us = maybe(row.stationary_since_us)?;
            track.max_confidence = row.max_confidence;
            Some((id, track))
        })
        .collect();
    // Only a closed row ends an entry: the store's recovery has closed every row it found open.
    let incidents = incidents
        .into_iter()
        .filter_map(|(id, _)| {
            let incident = stored.get(&id).filter(|i| i.end_us.is_some())?;
            Some((id, incident.clone()))
        })
        .collect();
    (tracks, incidents)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sw_analysis_store::{IncidentRow, RunId};
    use uuid::Uuid;

    const TRACK: &str = "00000000-0000-4000-8000-0000000000e1";
    const INCIDENT: &str = "00000000-0000-4000-8000-0000000000e2";
    const OTHER_TRACK: &str = "00000000-0000-4000-8000-0000000000e3";
    const ZONE: &str = "00000000-0000-4000-8000-0000000000e4";
    const CAMERA: &str = "00000000-0000-4000-8000-0000000000e5";

    fn id(text: &str) -> Id {
        text.to_owned().try_into().unwrap()
    }

    #[test]
    fn a_recovered_row_reaches_the_mirror_whole() {
        // The mirror's last values, older than the store's rows.
        let track: Track = serde_json::from_value(json!({
            "camera_id": CAMERA, "analysis_run_id": null, "model_version": "fake@1", "class": 1,
            "start_us": 1_000, "last_us": 2_000, "end_us": null, "end_reason": null, "confirmed_us": 1_500,
            "moved_us": null, "stationary_since_us": null, "zone_ids": [ZONE], "max_confidence": 100,
            "predecessor_id": null, "successor_id": null, "attributes": {}
        }))
        .unwrap();
        let incident: Incident = serde_json::from_value(json!({
            "camera_id": CAMERA, "kind": "object", "start_us": 500, "end_us": null, "activity_start_us": 1_000,
            "activity_end_us": 2_000, "track_ids": [TRACK], "classes": [1], "zone_ids": [], "snapshot": null,
            "motion_peak": null
        }))
        .unwrap();
        let recovered = Recovered {
            tracks: vec![TrackRow {
                uuid: Uuid::parse_str(TRACK).unwrap(),
                run: RunId(1),
                camera: CAMERA.into(),
                class: 1,
                start_us: 1_000,
                last_us: 3_000,
                end_us: Some(3_000),
                end_reason: Some("server_restart".into()),
                confirmed_us: Some(1_500),
                moved_us: Some(2_500),
                counted_us: None,
                stationary_since_us: None,
                max_confidence: 60_000,
                samples: 9,
            }],
            incidents: vec![],
        };
        // The store's incident as the list and its GET give it: closed, its fields all from the row.
        let stored_incident = sw_serve::incident_to_api(&sw_analysis_store::IncidentRecord {
            row: IncidentRow {
                uuid: Uuid::parse_str(INCIDENT).unwrap(),
                run: RunId(1),
                camera: CAMERA.into(),
                kind: "object".into(),
                start_us: 500,
                end_us: Some(8_000),
                activity_start_us: 1_000,
                activity_end_us: 3_000,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: Some("server_restart".into()),
                tracks: vec![
                    Uuid::parse_str(TRACK).unwrap(),
                    Uuid::parse_str(OTHER_TRACK).unwrap(),
                ],
                classes: vec![(1, 1), (3, 2)],
                zones: vec![ZONE.into()],
                region: None,
                with_person: None,
            },
            snapshot_at_us: None,
            snapshot_widths: vec![],
            snapshot_subject: None,
            related: vec![],
            found_later: None,
            area_us: None,
        })
        .incident;
        // A row still open is never an end (the reconcile ends that entry itself).
        let mut open = stored_incident.clone();
        open.end_us = None;
        let stored = BTreeMap::from([
            (id(INCIDENT), stored_incident.clone()),
            (id(OTHER_TRACK), open),
        ]);
        let (tracks, incidents) = terminal(
            &recovered,
            &stored,
            vec![(id(TRACK), track)],
            vec![
                (id(INCIDENT), incident.clone()),
                (id(OTHER_TRACK), incident.clone()),
                (id(ZONE), incident),
            ],
        );
        let t = &tracks[0].1;
        assert_eq!(i64::from(t.last_us), 3_000);
        assert_eq!(t.end_us.map(i64::from), Some(3_000));
        assert_eq!(t.end_reason.as_deref(), Some("server_restart"));
        assert_eq!(t.moved_us.map(i64::from), Some(2_500));
        assert_eq!(t.max_confidence, 60_000);
        // What the row does not hold stays the mirror's.
        assert_eq!(t.zone_ids, vec![id(ZONE)]);
        assert_eq!(t.model_version.as_deref(), Some("fake@1"));
        assert_eq!(incidents.len(), 1);
        assert_eq!(incidents[0].0, id(INCIDENT));
        assert_eq!(
            serde_json::to_value(&incidents[0].1).unwrap(),
            serde_json::to_value(&stored_incident).unwrap()
        );
        let i = &incidents[0].1;
        assert_eq!(i64::from(i.activity_end_us), 3_000);
        assert_eq!(i.end_us.map(i64::from), Some(8_000));
        assert_eq!(i.track_ids, vec![id(TRACK), id(OTHER_TRACK)]);
        assert_eq!(i.classes, vec![1, 3]);
        assert_eq!(i.zone_ids, vec![id(ZONE)]);
    }

    /// In the production order: the restart publishes the incident's end
    /// before the pack check, which runs at the analysis thread's first tick. A writer with durable packs syncs a
    /// snapshot's pack before its rows commit, so a crash can leave only an append whose rows never committed past
    /// them: the check cuts that tail and nothing the end names, and the end, the list and the GET agree before the
    /// check and after it.
    #[test]
    fn a_recovered_incident_names_its_snapshot_as_the_store_holds_it_before_and_after_the_pack_check()
     {
        let dir = tempfile::tempdir().unwrap();
        let images = dir.path().join("images");
        let mut store = AnalysisStore::open(&dir.path().join("analysis.sqlite"), &images).unwrap();
        let mut control = Control::open(dir.path()).unwrap();
        let run = store
            .live_run(sw_analysis_store::NewRun {
                kind: sw_analysis_store::RunKind::Live,
                model: "fake@1".into(),
                model_sha256: "fake".into(),
                compute: "cpu".into(),
                label: None,
                started_us: 0,
            })
            .unwrap()
            .id;
        let incident = Uuid::parse_str(INCIDENT).unwrap();
        let mut row = IncidentRow {
            uuid: incident,
            run,
            camera: CAMERA.into(),
            kind: "object".into(),
            start_us: 500_000,
            end_us: None,
            activity_start_us: 1_000_000,
            activity_end_us: 3_000_000,
            snapshot: None,
            motion_peak: None,
            motion_grid: None,
            detector_ran: Some(true),
            camera_kind: None,
            topic: None,
            end_reason: None,
            tracks: vec![],
            classes: vec![(1, 1)],
            zones: vec![],
            region: None,
            with_person: None,
        };
        store
            .apply(vec![sw_analysis_store::WriteOp::Incident(row.clone())])
            .unwrap();
        let crop = sw_geom::Rect::new(0.25, 0.5, 0.334_375, 1.0 / 3.0).unwrap();
        let snapshot = stored_snapshot(&mut store, incident, 2_000_000, Some(crop), false);
        row.snapshot = Some(snapshot);
        store
            .apply(vec![sw_analysis_store::WriteOp::Incident(row)])
            .unwrap();
        // The mirror names the crop as published before the crash.
        let mirrored: Incident = serde_json::from_value(json!({
            "camera_id": CAMERA, "kind": "object", "start_us": 500_000, "end_us": null,
            "activity_start_us": 1_000_000, "activity_end_us": 3_000_000, "track_ids": [], "classes": [1],
            "zone_ids": [], "motion_peak": null, "detector_ran": true,
            "snapshot": {"id": snapshot.to_string(), "at_us": 2_000_000, "widths": [320, 640],
                "subject": {"region": {"x": 0.25, "y": 0.5, "width": 0.334375, "height": 0.333333}, "widths": [214]}}
        }))
        .unwrap();
        control
            .authorized(Credential::Owner, "unix", |a| {
                a.publish_analysis(vec![AnalysisChange::IncidentUpsert {
                    id: id(INCIDENT),
                    incident: mirrored,
                }])
            })
            .unwrap();
        // The crash left an append whose rows never committed after the snapshot's pictures.
        let pack = images.join(format!("snapshot/{CAMERA}/1970-01-01.pack"));
        let committed = std::fs::metadata(&pack).unwrap().len();
        {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&pack)
                .unwrap();
            file.write_all(&[0xee; 64]).unwrap();
        }

        recover(
            &mut store,
            &mut control,
            &sw_serve::Recorder::default(),
            &BTreeMap::new(),
            5_000_000,
        )
        .unwrap();
        let ended = last_incident_ends(dir.path());
        let reader = store.reader().unwrap();
        let read = |reader: &sw_analysis_store::StoreReader| {
            let get = serde_json::to_value(
                sw_serve::incident_to_api(&reader.incident(incident).unwrap().unwrap()).incident,
            )
            .unwrap();
            let (page, _) = reader
                .incidents(&sw_analysis_store::IncidentQuery::default())
                .unwrap();
            let listed =
                serde_json::to_value(sw_serve::incident_to_api(&page[0]).incident).unwrap();
            assert_eq!(listed, get);
            get
        };
        let get = read(&reader);
        assert_eq!(get["snapshot"]["id"], snapshot.to_string());
        assert_eq!(get["snapshot"]["subject"]["widths"], json!([214]));
        assert_eq!(ended[INCIDENT], get);
        // The pack check at the analysis thread's first tick cuts only the tail.
        assert!(repair(&mut store).unwrap());
        assert_eq!(std::fs::metadata(&pack).unwrap().len(), committed);
        assert_eq!(ended[INCIDENT], read(&reader));
    }

    /// The incidents' terminal upserts in the control database's last journal entry, by id.
    fn last_incident_ends(data: &Path) -> BTreeMap<String, serde_json::Value> {
        let journal = rusqlite::Connection::open(data.join("config.db")).unwrap();
        let changes: String = journal
            .query_row(
                "SELECT changes FROM control_journal ORDER BY revision DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let changes: Vec<serde_json::Value> = serde_json::from_str(&changes).unwrap();
        changes
            .iter()
            .filter(|c| c["op"] == "upsert" && c["entry"]["resource"]["kind"] == "incident")
            .map(|c| {
                (
                    c["entry"]["id"].as_str().unwrap().to_owned(),
                    c["entry"]["resource"]["data"].clone(),
                )
            })
            .collect()
    }

    /// A snapshot stored for `incident` at `at_us` (both widths, and a crop when `crop` is given).
    fn stored_snapshot(
        store: &mut AnalysisStore,
        incident: Uuid,
        at_us: i64,
        crop: Option<sw_geom::Rect>,
        late: bool,
    ) -> Uuid {
        use sw_analysis_store::{Image, NewSnapshot, NewSubject};
        let uuid = Uuid::new_v4();
        let image = |width: u16, height: u16| Image {
            width,
            height,
            bytes: vec![0x5a; 40],
        };
        let snapshot = NewSnapshot {
            uuid,
            incident,
            camera: CAMERA.into(),
            at_us,
            media_type: "image/webp".into(),
            boxes_json: "[]".into(),
            subject: crop.map(|region| NewSubject {
                region,
                image: image(214, 120),
            }),
        };
        let images = vec![image(640, 360), image(320, 180)];
        if late {
            store.append_late_snapshot(snapshot, images).unwrap();
        } else {
            store.append_snapshot(snapshot, images).unwrap();
        }
        uuid
    }

    /// After a crash in any of the windows where the store's incident row and the live mirror can name different
    /// snapshots, the restart's terminal upsert for each incident the store holds is the incident as `GET /incidents`
    /// and `GET /incidents/{id}` give it, naming the newest snapshot the store holds for it, crop and widths included.
    #[test]
    fn after_a_crash_the_end_the_list_and_the_get_name_the_same_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = AnalysisStore::open(
            &dir.path().join("analysis.sqlite"),
            &dir.path().join("images"),
        )
        .unwrap();
        let mut control = Control::open(dir.path()).unwrap();
        let run = store
            .live_run(sw_analysis_store::NewRun {
                kind: sw_analysis_store::RunKind::Live,
                model: "fake@1".into(),
                model_sha256: "fake".into(),
                compute: "cpu".into(),
                label: None,
                started_us: 0,
            })
            .unwrap()
            .id;
        let row = |uuid: Uuid, end_us: Option<i64>, snapshot: Option<Uuid>| IncidentRow {
            uuid,
            run,
            camera: CAMERA.into(),
            kind: "object".into(),
            start_us: 500_000,
            end_us,
            activity_start_us: 1_000_000,
            activity_end_us: 20_000_000,
            snapshot,
            motion_peak: None,
            motion_grid: None,
            detector_ran: Some(true),
            camera_kind: None,
            topic: None,
            end_reason: end_us.map(|_| "quiet".to_owned()),
            tracks: vec![],
            classes: vec![(1, 1)],
            zones: vec![],
            region: None,
            with_person: None,
        };
        let write = |store: &mut AnalysisStore, row: IncidentRow| {
            store
                .apply(vec![sw_analysis_store::WriteOp::Incident(row)])
                .unwrap();
        };
        let crop = sw_geom::Rect::new(0.25, 0.5, 0.334_375, 1.0 / 3.0).unwrap();
        let [ahead, behind, closed, rowless] = std::array::from_fn(|_| Uuid::new_v4());

        // The mirror ahead of the row: a snapshot stored and published, the write naming it still in the writer's
        // batch at the crash.
        write(&mut store, row(ahead, None, None));
        let older = stored_snapshot(&mut store, ahead, 2_000_000, None, false);
        write(&mut store, row(ahead, None, Some(older)));
        let ahead_newest = stored_snapshot(&mut store, ahead, 3_000_000, Some(crop), false);
        // Both behind the store: a snapshot stored, named by neither at the crash.
        write(&mut store, row(behind, None, None));
        let older = stored_snapshot(&mut store, behind, 2_000_000, None, false);
        write(&mut store, row(behind, None, Some(older)));
        let behind_newest = stored_snapshot(&mut store, behind, 3_000_000, None, false);
        let behind_mirrored = older;
        // The row closed (and a late snapshot named on it), the mirror's end not yet published at the crash.
        write(&mut store, row(closed, None, None));
        let older = stored_snapshot(&mut store, closed, 2_000_000, None, false);
        write(&mut store, row(closed, Some(25_000_000), Some(older)));
        let closed_newest = stored_snapshot(&mut store, closed, 3_000_000, Some(crop), true);
        let closed_mirrored = older;

        // The mirror as the crash left it.
        let mirrored = |snapshot: Option<Uuid>| -> Incident {
            serde_json::from_value(json!({
                "camera_id": CAMERA, "kind": "object", "start_us": 500_000, "end_us": null,
                "activity_start_us": 1_000_000, "activity_end_us": 15_000_000, "track_ids": [], "classes": [1],
                "zone_ids": [], "motion_peak": null, "detector_ran": true,
                "snapshot": snapshot.map(|s| json!({"id": s.to_string(), "at_us": 2_000_000, "widths": [320, 640],
                    "subject": null}))
            }))
            .unwrap()
        };
        let entry = |uuid: Uuid| id(&uuid.to_string());
        control
            .authorized(Credential::Owner, "unix", |a| {
                a.publish_analysis(vec![
                    AnalysisChange::IncidentUpsert {
                        id: entry(ahead),
                        incident: mirrored(Some(ahead_newest)),
                    },
                    AnalysisChange::IncidentUpsert {
                        id: entry(behind),
                        incident: mirrored(Some(behind_mirrored)),
                    },
                    AnalysisChange::IncidentUpsert {
                        id: entry(closed),
                        incident: mirrored(Some(closed_mirrored)),
                    },
                    AnalysisChange::IncidentUpsert {
                        id: entry(rowless),
                        incident: mirrored(None),
                    },
                ])
            })
            .unwrap();

        recover(
            &mut store,
            &mut control,
            &sw_serve::Recorder::default(),
            &BTreeMap::new(),
            5_000_000,
        )
        .unwrap();

        let ended = last_incident_ends(dir.path());
        assert_eq!(ended.len(), 4, "{ended:?}");

        let reader = store.reader().unwrap();
        let (page, _) = reader
            .incidents(&sw_analysis_store::IncidentQuery::default())
            .unwrap();
        for (uuid, snapshot) in [
            (ahead, ahead_newest),
            (behind, behind_newest),
            (closed, closed_newest),
        ] {
            let get = serde_json::to_value(
                sw_serve::incident_to_api(&reader.incident(uuid).unwrap().unwrap()).incident,
            )
            .unwrap();
            let listed = page.iter().find(|r| r.row.uuid == uuid).unwrap();
            let listed = serde_json::to_value(sw_serve::incident_to_api(listed).incident).unwrap();
            let end = &ended[&uuid.to_string()];
            assert_eq!(get["snapshot"]["id"], snapshot.to_string(), "{uuid}: {get}");
            assert_eq!(end, &get, "{uuid}");
            assert_eq!(listed, get, "{uuid}");
        }
        // The newest snapshots' crops and widths, as stored.
        let end = &ended[&ahead.to_string()];
        assert_eq!(end["snapshot"]["widths"], json!([320, 640]));
        assert_eq!(end["snapshot"]["subject"]["widths"], json!([214]));
        assert_eq!(ended[&closed.to_string()]["end_us"], 25_000_000);
        // An entry the store has no row for ends as the mirror had it.
        let end = &ended[&rowless.to_string()];
        assert_eq!(end["end_us"], 15_000_000);
        assert_eq!(end["snapshot"], serde_json::Value::Null);

        // A second recovery pass changes neither the incident rows nor the journal.
        let before: Vec<serde_json::Value> = [ahead, behind, closed]
            .into_iter()
            .map(|uuid| get_and_list(&store, uuid))
            .collect();
        let revision = journal_revision(dir.path());
        recover(
            &mut store,
            &mut control,
            &sw_serve::Recorder::default(),
            &BTreeMap::new(),
            5_000_000,
        )
        .unwrap();
        let after: Vec<serde_json::Value> = [ahead, behind, closed]
            .into_iter()
            .map(|uuid| get_and_list(&store, uuid))
            .collect();
        assert_eq!(after, before);
        assert_eq!(journal_revision(dir.path()), revision);
    }

    /// A store and a control database in `dir`, with a live run.
    fn fixture(dir: &Path) -> (AnalysisStore, Control, sw_analysis_store::RunId) {
        let mut store =
            AnalysisStore::open(&dir.join("analysis.sqlite"), &dir.join("images")).unwrap();
        let control = Control::open(dir).unwrap();
        let run = store
            .live_run(sw_analysis_store::NewRun {
                kind: sw_analysis_store::RunKind::Live,
                model: "fake@1".into(),
                model_sha256: "fake".into(),
                compute: "cpu".into(),
                label: None,
                started_us: 0,
            })
            .unwrap()
            .id;
        (store, control, run)
    }

    /// An open object incident's row on `CAMERA`, its activity ending at `activity_end_us`.
    fn open_row(
        uuid: Uuid,
        run: sw_analysis_store::RunId,
        activity_end_us: i64,
        snapshot: Option<Uuid>,
    ) -> IncidentRow {
        IncidentRow {
            uuid,
            run,
            camera: CAMERA.into(),
            kind: "object".into(),
            start_us: 500_000,
            end_us: None,
            activity_start_us: 1_000_000,
            activity_end_us,
            snapshot,
            motion_peak: None,
            motion_grid: None,
            detector_ran: Some(true),
            camera_kind: None,
            topic: None,
            end_reason: None,
            tracks: vec![],
            classes: vec![(1, 1)],
            zones: vec![],
            region: None,
            with_person: None,
        }
    }

    /// The incident as the mirror publishes it on `CAMERA`.
    fn mirrored_incident(
        activity_end_us: i64,
        end_us: Option<i64>,
        snapshot: Option<(Uuid, i64)>,
    ) -> Incident {
        serde_json::from_value(json!({
            "camera_id": CAMERA, "kind": "object", "start_us": 500_000, "end_us": end_us,
            "activity_start_us": 1_000_000, "activity_end_us": activity_end_us, "track_ids": [], "classes": [1],
            "zone_ids": [], "motion_peak": null, "detector_ran": true,
            "snapshot": snapshot.map(|(s, at)| json!({"id": s.to_string(), "at_us": at, "widths": [320, 640],
                "subject": null}))
        }))
        .unwrap()
    }

    /// The incident `uuid` as its GET gives it, after checking the list gives the same.
    fn get_and_list(store: &AnalysisStore, uuid: Uuid) -> serde_json::Value {
        let reader = store.reader().unwrap();
        let get = serde_json::to_value(
            sw_serve::incident_to_api(&reader.incident(uuid).unwrap().unwrap()).incident,
        )
        .unwrap();
        let (page, _) = reader
            .incidents(&sw_analysis_store::IncidentQuery::default())
            .unwrap();
        let listed = page.iter().find(|r| r.row.uuid == uuid).unwrap();
        assert_eq!(
            serde_json::to_value(sw_serve::incident_to_api(listed).incident).unwrap(),
            get
        );
        get
    }

    /// The mirror published the incident's end naming A while the writer's batch still held its
    /// close, and B (stored for it while the writer still saw it open) was never named. Recovery closes the row as
    /// the published end says, so the list and the GET name A, with the end's activity end and end.
    #[test]
    fn an_incident_whose_end_was_published_closes_as_that_end_says() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, mut control, run) = fixture(dir.path());
        let incident = Uuid::parse_str(INCIDENT).unwrap();
        let write = |store: &mut AnalysisStore, row: IncidentRow| {
            store
                .apply(vec![sw_analysis_store::WriteOp::Incident(row)])
                .unwrap();
        };
        write(&mut store, open_row(incident, run, 10_000_000, None));
        let a = stored_snapshot(&mut store, incident, 2_000_000, None, false);
        write(&mut store, open_row(incident, run, 10_000_000, Some(a)));
        stored_snapshot(&mut store, incident, 3_000_000, None, false);
        control
            .authorized(Credential::Owner, "unix", |a_| {
                a_.publish_analysis(vec![
                    AnalysisChange::IncidentUpsert {
                        id: id(INCIDENT),
                        incident: mirrored_incident(10_000_000, None, Some((a, 2_000_000))),
                    },
                    AnalysisChange::IncidentEnd {
                        id: id(INCIDENT),
                        incident: mirrored_incident(
                            12_000_000,
                            Some(17_000_000),
                            Some((a, 2_000_000)),
                        ),
                    },
                ])
            })
            .unwrap();

        recover(
            &mut store,
            &mut control,
            &sw_serve::Recorder::default(),
            &BTreeMap::new(),
            5_000_000,
        )
        .unwrap();
        let get = get_and_list(&store, incident);
        assert_eq!(get["snapshot"]["id"], a.to_string(), "{get}");
        assert_eq!(get["activity_end_us"], 12_000_000);
        assert_eq!(get["end_us"], 17_000_000);
    }

    /// The wall clock stepped back by 11 minutes before the mirror published the incident's end, so
    /// the journal entry's time is earlier than the incident's start. Recovery still finds the end (by the incident's
    /// identity, in journal order) and closes the row as it says, and a second restart leaves it unchanged.
    #[test]
    fn an_end_published_after_the_clock_stepped_back_is_still_found() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, mut control, run) = fixture(dir.path());
        let incident = Uuid::parse_str(INCIDENT).unwrap();
        // The incident's times are 11 minutes ahead of the clock the journal writes with.
        let t = journal_now_us() + 660_000_000;
        let row = |snapshot| {
            let mut row = open_row(incident, run, t + 10_000_000, snapshot);
            row.start_us = t;
            row.activity_start_us = t + 500_000;
            row
        };
        store
            .apply(vec![sw_analysis_store::WriteOp::Incident(row(None))])
            .unwrap();
        let a = stored_snapshot(&mut store, incident, t + 2_000_000, None, false);
        store
            .apply(vec![sw_analysis_store::WriteOp::Incident(row(Some(a)))])
            .unwrap();
        stored_snapshot(&mut store, incident, t + 3_000_000, None, false);
        let published = |activity_end_us: i64, end_us: Option<i64>| {
            let mut i = mirrored_incident(activity_end_us, end_us, Some((a, t + 2_000_000)));
            i.start_us = TimeUs::try_from(t).unwrap();
            i.activity_start_us = TimeUs::try_from(t + 500_000).unwrap();
            i
        };
        control
            .authorized(Credential::Owner, "unix", |c| {
                c.publish_analysis(vec![
                    AnalysisChange::IncidentUpsert {
                        id: id(INCIDENT),
                        incident: published(t + 10_000_000, None),
                    },
                    AnalysisChange::IncidentEnd {
                        id: id(INCIDENT),
                        incident: published(t + 18_000_000, Some(t + 23_000_000)),
                    },
                ])
            })
            .unwrap();

        let restart = |store: &mut AnalysisStore, control: &mut Control| {
            recover(
                store,
                control,
                &sw_serve::Recorder::default(),
                &BTreeMap::new(),
                5_000_000,
            )
            .unwrap();
        };
        restart(&mut store, &mut control);
        let get = get_and_list(&store, incident);
        assert_eq!(get["snapshot"]["id"], a.to_string(), "{get}");
        assert_eq!(get["activity_end_us"], t + 18_000_000);
        assert_eq!(get["end_us"], t + 23_000_000);
        let revision = journal_revision(dir.path());
        restart(&mut store, &mut control);
        assert_eq!(get_and_list(&store, incident), get);
        assert_eq!(journal_revision(dir.path()), revision);
    }

    /// The wall clock the control database stamps its journal with.
    fn journal_now_us() -> i64 {
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        i64::try_from(since.as_micros()).unwrap()
    }

    /// The control journal's newest revision.
    fn journal_revision(data: &Path) -> i64 {
        rusqlite::Connection::open(data.join("config.db"))
            .unwrap()
            .query_row("SELECT max(revision) FROM control_journal", [], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// The mirror's published activity end is a floor. The row's activity ends at 10 s, the active
    /// entry already reported activity through 18 s, and the post-roll is 5 s: the end, the list and the GET say
    /// activity through 18 s, ending at 23 s.
    #[test]
    fn the_published_activity_end_is_a_floor() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, mut control, run) = fixture(dir.path());
        let incident = Uuid::parse_str(INCIDENT).unwrap();
        store
            .apply(vec![sw_analysis_store::WriteOp::Incident(open_row(
                incident, run, 10_000_000, None,
            ))])
            .unwrap();
        control
            .authorized(Credential::Owner, "unix", |a| {
                a.publish_analysis(vec![AnalysisChange::IncidentUpsert {
                    id: id(INCIDENT),
                    incident: mirrored_incident(18_000_000, None, None),
                }])
            })
            .unwrap();

        recover(
            &mut store,
            &mut control,
            &sw_serve::Recorder::default(),
            &BTreeMap::new(),
            5_000_000,
        )
        .unwrap();
        let get = get_and_list(&store, incident);
        assert_eq!(get["activity_end_us"], 18_000_000, "{get}");
        assert_eq!(get["end_us"], 23_000_000);
        assert_eq!(last_incident_ends(dir.path())[INCIDENT], get);
    }

    /// A publication applies only when its camera matches the store's open row as well as its id.
    /// An active entry with the incident's id on another camera gives no activity floor, and a journal end with the id
    /// on another camera (here ending before the row's activity starts, which the store would refuse) is not applied
    /// and does not abort the recovery: both incidents close from the store, as unpublished ones.
    #[test]
    fn a_publication_for_another_camera_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, mut control, run) = fixture(dir.path());
        let (active, ended) = (Uuid::new_v4(), Uuid::new_v4());
        for incident in [active, ended] {
            store
                .apply(vec![sw_analysis_store::WriteOp::Incident(open_row(
                    incident, run, 10_000_000, None,
                ))])
                .unwrap();
        }
        let elsewhere = |activity_end_us: i64, end_us: Option<i64>| {
            let mut i = mirrored_incident(activity_end_us, end_us, None);
            i.camera_id = id(OTHER_TRACK);
            i
        };
        let mut early = elsewhere(200_000, Some(400_000));
        early.start_us = TimeUs::try_from(100_000).unwrap();
        early.activity_start_us = TimeUs::try_from(100_000).unwrap();
        control
            .authorized(Credential::Owner, "unix", |c| {
                c.publish_analysis(vec![
                    AnalysisChange::IncidentUpsert {
                        id: id(&active.to_string()),
                        incident: elsewhere(18_000_000, None),
                    },
                    AnalysisChange::IncidentEnd {
                        id: id(&ended.to_string()),
                        incident: early,
                    },
                ])
            })
            .unwrap();

        recover(
            &mut store,
            &mut control,
            &sw_serve::Recorder::default(),
            &BTreeMap::new(),
            5_000_000,
        )
        .unwrap();
        for incident in [active, ended] {
            let get = get_and_list(&store, incident);
            assert_eq!(get["activity_end_us"], 10_000_000, "{incident}: {get}");
            assert_eq!(get["end_us"], 15_000_000, "{incident}: {get}");
        }
    }

    /// The start-up cost of one open row with no publication against a control journal near its
    /// 256 MiB cap. Every journal row is unrelated, so the lookup scans them all with `instr` and decodes none.
    /// Ignored (it writes 256 MiB); run with `--ignored --nocapture` to print the time.
    #[test]
    #[ignore = "a bench: writes a 256 MiB journal"]
    fn recovery_against_a_full_journal_with_one_unmatched_row() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, mut control, run) = fixture(dir.path());
        store
            .apply(vec![sw_analysis_store::WriteOp::Incident(open_row(
                Uuid::new_v4(),
                run,
                10_000_000,
                None,
            ))])
            .unwrap();
        // 8 KiB rows of other tracks' upserts, as the mirror writes them, to just under the cap.
        let change = |n: usize| {
            json!({"op": "upsert", "entry": {"id": format!("00000000-0000-4000-8000-{n:012}"), "version": 3,
                "resource": {"kind": "track", "data": {"camera_id": CAMERA, "class": 1, "start_us": 1_000,
                "last_us": 2_000, "end_us": null, "zone_ids": [], "max_confidence": 100}}}})
        };
        let mut row = Vec::new();
        let mut n = 0;
        while serde_json::to_string(&row).unwrap().len() < 8 * 1024 {
            row.push(change(n));
            n += 1;
        }
        let row = serde_json::to_string(&row).unwrap();
        let rows = (256 * 1024 * 1024 - 1024 * 1024) / row.len();
        let mut db = rusqlite::Connection::open(dir.path().join("config.db")).unwrap();
        let tx = db.transaction().unwrap();
        {
            let mut insert = tx
                .prepare("INSERT INTO control_journal(created, changes) VALUES(?1, ?2)")
                .unwrap();
            let now = journal_now_us();
            for _ in 0..rows {
                insert.execute(rusqlite::params![now, row]).unwrap();
            }
        }
        tx.commit().unwrap();
        let bytes: i64 = db
            .query_row("SELECT bytes FROM control_history", [], |r| r.get(0))
            .unwrap();
        drop(db);

        let started = std::time::Instant::now();
        recover(
            &mut store,
            &mut control,
            &sw_serve::Recorder::default(),
            &BTreeMap::new(),
            5_000_000,
        )
        .unwrap();
        let took = started.elapsed();
        eprintln!(
            "recovery with one unmatched open row against {rows} journal rows, {bytes} bytes: {took:?}"
        );
    }
}
