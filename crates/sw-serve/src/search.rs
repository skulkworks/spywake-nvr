//! `GET /v0/incidents/search`: events found by words or by another event's pictures.
//!
//! The server hands over a [`Search`], which knows the model; this file asks the analysis store with it and keeps what a
//! search found for its next pages. What someone typed is held in memory for as long as those pages are, and never
//! written anywhere: nothing here logs a query or puts one in an error.
use crate::analysis::{
    CallerAccess, authorize_cameras, get_routes, incident_to_api, map_store_error, parse_area,
    parse_classes, parse_kinds, parse_zones, time_us_clamped,
};
use crate::{Shared, http::Proof};
use axum::{
    Json,
    response::{IntoResponse, Response},
};
use std::sync::{Arc, Mutex, atomic::AtomicUsize};
use std::time::{Duration, Instant};
use sw_analysis_store::{IncidentQuery, SearchQuery, Want};
use sw_api::{Id, IncidentSearchPage, IncidentSearchQuery};
use sw_control::{Error, Result};
use tokio::sync::Semaphore;
use uuid::Uuid;

/// The most events a search finds, whatever their number is.
const MOST: usize = 1000;
const DEFAULT_LIMIT: u16 = 50;
const MAX_LIMIT: u16 = 200;
/// The longest search text, in characters.
const MAX_TEXT: usize = 200;
/// How long the next pages of a search can be asked for.
const KEPT_FOR: Duration = Duration::from_secs(300);
/// Searches kept for one person, and for everyone: the oldest gives way.
const KEPT_EACH: usize = 8;
const KEPT: usize = 64;
/// Searches made at once, how many may wait, and for how long. Each may read hundreds of megabytes, so they have permits of
/// their own and never hold up the other reads.
const AT_ONCE: usize = 2;
const QUEUE: usize = 16;
const QUEUE_WAIT: Duration = Duration::from_secs(5);

/// The model searches go by now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Serving {
    /// Its number in the analysis store ([`sw_analysis_store::StoredModel`]).
    pub model: i64,
    /// The lowest score that counts for words.
    pub cut_off: f32,
    /// The lowest score that counts between events' pictures.
    pub similar_cut_off: f32,
    /// Events before this time may have no vectors yet; `None` once all have.
    pub searched_from_us: Option<i64>,
}

/// What the server's search gives the API.
pub trait Search: Send + Sync {
    /// The model to search with; `None` while there is none, or search is off.
    fn serving(&self) -> Option<Serving>;
    /// The vector of what someone typed, for the model number `model`; `None` when it can't be made. It may load the
    /// model first, so it is called on a thread that may block.
    fn words(&self, model: i64, typed: &str) -> Option<Vec<f32>>;
}

/// The API's side of search.
pub(crate) struct Searches {
    pub(crate) search: std::sync::RwLock<Option<Arc<dyn Search>>>,
    kept: Mutex<Vec<Kept>>,
    permits: Arc<Semaphore>,
    waiting: AtomicUsize,
}

impl Default for Searches {
    fn default() -> Self {
        Searches {
            search: std::sync::RwLock::new(None),
            kept: Mutex::new(Vec::new()),
            permits: Arc::new(Semaphore::new(AT_ONCE)),
            waiting: AtomicUsize::new(0),
        }
    }
}

/// What one search asked, which its next pages must ask again.
#[derive(Clone, PartialEq)]
struct Asked {
    principal: Id,
    q: Option<String>,
    similar_to: Option<Id>,
    /// The filters as they were sent.
    filters: [Option<String>; 5],
    range: (Option<i64>, Option<i64>),
}

/// Everything a caller may play back, and the cameras of it that a search goes over.
type Seen = (CallerAccess, Vec<String>);

/// What it found.
#[derive(Clone)]
struct Found {
    events: Arc<Vec<Uuid>>,
    searched_from_us: Option<i64>,
}

struct Kept {
    token: Uuid,
    asked: Asked,
    /// What the caller could play back then, and the cameras searched: with others the results would be other ones, or the
    /// event they are to be like out of reach.
    seen: Seen,
    found: Found,
    at: Instant,
}

impl Searches {
    pub(crate) fn serving(&self) -> Option<Serving> {
        self.search()?.serving()
    }

    fn search(&self) -> Option<Arc<dyn Search>> {
        let search = self.search.read().unwrap_or_else(|e| e.into_inner());
        search.clone()
    }

    /// Keeps what a search found, and gives the token its next pages come by.
    fn keep(&self, asked: Asked, seen: Seen, found: Found) -> Uuid {
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        kept.retain(|k| k.at.elapsed() < KEPT_FOR);
        let own = |k: &Kept| k.asked.principal == asked.principal;
        if kept.iter().filter(|k| own(k)).count() >= KEPT_EACH
            && let Some(oldest) = kept.iter().position(own)
        {
            kept.remove(oldest);
        }
        if kept.len() >= KEPT {
            kept.remove(0);
        }
        let token = Uuid::new_v4();
        kept.push(Kept {
            token,
            asked,
            seen,
            found,
            at: Instant::now(),
        });
        token
    }

    /// What the search `token` found, for a caller who asks the same again and may still play back the same.
    fn find(&self, token: Uuid, asked: &Asked, seen: &Seen) -> Result<Found> {
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        kept.retain(|k| k.at.elapsed() < KEPT_FOR);
        let found = kept.iter().find(|k| k.token == token);
        let found = found.ok_or(Error::Rule("expired"))?;
        if found.asked != *asked {
            return Err(Error::Rule("invalid_cursor"));
        }
        if found.seen != *seen {
            return Err(Error::Rule("expired"));
        }
        Ok(found.found.clone())
    }
}

/// A cursor: the search it is of and how many of its events came before.
fn read_cursor(raw: &str) -> Option<(Uuid, usize)> {
    let (token, before) = raw.split_once('.')?;
    Some((Uuid::try_parse(token).ok()?, before.parse().ok()?))
}

/// `GET /v0/incidents/search`
pub(crate) async fn incidents(s: Arc<Shared>, proof: Proof, query: &str) -> Result<Response> {
    let caller = proof.clone();
    let cameras = authorize_cameras(&s, proof, query).await?;
    let (principal, access) = s
        .read(move |c| {
            caller.read_only(c, |a| {
                let principal = a.session().principal_id.clone();
                Ok((principal, CallerAccess::from_authorized(a)?))
            })
        })
        .await?;
    let malformed = || Error::Rule("malformed");
    let q: IncidentSearchQuery = serde_urlencoded::from_str(query).map_err(|_| malformed())?;
    let typed = q.q.as_deref().map(str::trim);
    let fits = |t: &str| (1..=MAX_TEXT).contains(&t.chars().count());
    if typed.is_some() == q.similar_to.is_some() || !typed.is_none_or(fits) {
        return Err(malformed());
    }
    let start_us = q.start_us.map(i64::from);
    let end_us = q.end_us.map(i64::from);
    let area = parse_area(q.area.as_deref(), &cameras, q.cameras.is_some())?;
    let classes = parse_classes(q.classes.as_deref())?;
    let events = IncidentQuery {
        cameras: cameras.clone(),
        classes: classes.clone(),
        zones: parse_zones(q.zones.as_deref())?,
        kinds: parse_kinds(q.kinds.as_deref())?,
        start_us,
        end_us,
        area: area.clone(),
        ..IncidentQuery::default()
    };
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) || start_us.zip(end_us).is_some_and(|(s, e)| e <= s) {
        return Err(Error::Rule("invalid_value"));
    }
    let cursor = match q.cursor.as_deref() {
        Some(raw) => Some(read_cursor(raw).ok_or(Error::Rule("invalid_cursor"))?),
        None => None,
    };
    let asked = Asked {
        principal,
        q: typed.map(str::to_owned),
        similar_to: q.similar_to,
        filters: [q.cameras, q.classes, q.zones, q.kinds, q.area],
        range: (start_us, end_us),
    };
    let seen = (access, cameras.clone());
    let (found, token, before) = match cursor {
        Some((token, before)) => {
            let found = s.searches.find(token, &asked, &seen)?;
            (found, Some(token), before)
        }
        None => {
            let found = search(&s, &asked, events, seen.0.clone()).await?;
            let more = found.events.len() > usize::from(limit);
            let token = more.then(|| s.searches.keep(asked, seen, found.clone()));
            (found, token, 0)
        }
    };
    let routes = get_routes(&s)?;
    let page = s
        .run_read(move || -> Result<IncidentSearchPage> {
            let end = before.saturating_add(usize::from(limit));
            let reader = (routes.reader)().map_err(map_store_error)?;
            let mut items = Vec::new();
            for id in found.events.iter().take(end).skip(before) {
                // One deleted since the search is left out, and one on a camera the caller no longer sees.
                let record = reader.incident(*id).map_err(map_store_error)?;
                if let Some(mut record) = record.filter(|r| cameras.contains(&r.row.camera)) {
                    if let Some(area) = &area {
                        record.area_us = reader
                            .area_us(*id, area, &classes)
                            .map_err(map_store_error)?;
                    }
                    items.push(incident_to_api(&record));
                }
            }
            Ok(IncidentSearchPage {
                items,
                total: (found.events.len() as u64).try_into()?,
                next_cursor: token
                    .filter(|_| found.events.len() > end)
                    .map(|token| format!("{}.{end}", token.simple())),
                searched_from_us: found.searched_from_us.map(time_us_clamped),
            })
        })
        .await?;
    Ok(Json(page).into_response())
}

/// Makes a search: which events are near to what was asked, best first.
async fn search(
    s: &Shared,
    asked: &Asked,
    events: IncidentQuery,
    access: CallerAccess,
) -> Result<Found> {
    let none = Error::Rule("search_unavailable");
    let search = s.searches.search().ok_or(none)?;
    let serving = search.serving().ok_or(Error::Rule("search_unavailable"))?;
    let routes = get_routes(s)?;
    let similar_to = match &asked.similar_to {
        Some(id) => Some(Uuid::parse_str(id.as_str()).map_err(|_| Error::Rule("malformed"))?),
        None => None,
    };
    let found = |events: Vec<Uuid>| Found {
        events: Arc::new(events),
        searched_from_us: serving.searched_from_us,
    };
    if events.cameras.is_empty() && similar_to.is_none() {
        return Ok(found(vec![]));
    }
    let typed = asked.q.clone();
    let permit =
        Shared::permit_in(&s.searches.permits, &s.searches.waiting, QUEUE, QUEUE_WAIT).await?;
    let ids = tokio::task::spawn_blocking(move || -> Result<Vec<Uuid>> {
        let _permit = permit;
        let reader = (routes.reader)().map_err(map_store_error)?;
        let (wants, cut_off) = match (typed, similar_to) {
            (Some(typed), _) => {
                let vector = search.words(serving.model, &typed);
                let want = vector.as_deref().and_then(Want::new);
                let want = want.ok_or(Error::Rule("search_unavailable"))?;
                (vec![want], serving.cut_off)
            }
            (None, Some(id)) => {
                let event = reader
                    .searched_event(id, serving.model)
                    .map_err(map_store_error)?
                    .filter(|e| access.allows_camera_str(&e.camera))
                    .ok_or(Error::Rule("not_found"))?;
                if event.wants.is_empty() {
                    return Err(Error::Rule("not_searchable"));
                }
                (event.wants, serving.similar_cut_off)
            }
            (None, None) => return Err(Error::Rule("malformed")),
        };
        // An empty list of cameras would mean all of them.
        if events.cameras.is_empty() {
            return Ok(vec![]);
        }
        let query = SearchQuery {
            events,
            model: serving.model,
            wants,
            but: similar_to,
            cut_off,
            most: MOST,
        };
        let found = reader.search(&query).map_err(map_store_error)?;
        Ok(found.into_iter().map(|(id, _)| id).collect())
    })
    .await
    .map_err(|_| Error::Unavailable)??;
    Ok(found(ids))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::tests::{CAM_A, CAM_B, Harness, SEC, id, make_incident, make_track};
    use serde_json::Value;
    use sw_analysis_store::{Image, NewSnapshot, Place, SampleRow, SearchStore, WriteOp};
    use sw_api::PutGrant;

    /// Knows two words, "van" and "dog", each a direction of its own; it can be switched off.
    struct Words {
        model: i64,
        on: std::sync::atomic::AtomicBool,
    }

    impl Search for Words {
        fn serving(&self) -> Option<Serving> {
            let on = self.on.load(std::sync::atomic::Ordering::Relaxed);
            on.then_some(Serving {
                model: self.model,
                cut_off: 0.5,
                similar_cut_off: 0.9,
                searched_from_us: Some(7),
            })
        }

        fn words(&self, model: i64, typed: &str) -> Option<Vec<f32>> {
            assert_eq!(model, self.model);
            match typed {
                "van" => Some(vec![1.0, 0.0, 0.0]),
                "dog" => Some(vec![0.0, 1.0, 0.0]),
                _ => None,
            }
        }
    }

    /// Events 1 to 5 look like a van, less so the higher their number; the even ones are on camera B. 6 is a dog on A and
    /// 7 has no vectors.
    async fn seeded() -> (Harness, Arc<Words>) {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        h.add_camera(CAM_B, "Back").await;
        let mut vectors = std::collections::HashMap::new();
        for n in 1..=7u8 {
            let uuid = Uuid::from_u128(u128::from(n));
            let camera = if n % 2 == 0 && n < 6 { CAM_B } else { CAM_A };
            let at = i64::from(n) * 60 * SEC;
            let class = if n == 6 { 18 } else { 3 };
            let mut row = make_incident(
                uuid,
                h.run_id,
                camera,
                "object",
                at,
                Some(at + SEC),
                at,
                at + SEC,
                vec![(class, 1)],
                vec![],
            );
            h.apply(vec![WriteOp::Incident(row.clone())]);
            if n == 7 {
                continue;
            }
            let picture = Uuid::new_v4();
            let new = NewSnapshot {
                uuid: picture,
                incident: uuid,
                camera: camera.into(),
                at_us: at,
                media_type: "image/webp".into(),
                boxes_json: "[]".into(),
                subject: None,
            };
            let still = Image {
                width: 640,
                height: 360,
                bytes: vec![1],
            };
            let mut store = h.store.lock().unwrap();
            store.append_snapshot(new, vec![still]).unwrap();
            row.snapshot = Some(picture);
            store.apply(vec![WriteOp::Incident(row)]).unwrap();
            let vector = if n == 6 {
                vec![0, 100, 0]
            } else {
                vec![100, 0, n as i8 * 8]
            };
            vectors.insert(uuid, vector);
        }
        let mut store = SearchStore::open(&h.dir.path().join("analysis.sqlite")).unwrap();
        let model = store.model("test").unwrap();
        while let Some(m) = store
            .next(model, Place::NEWEST, i64::MIN, i64::MAX)
            .unwrap()
            .missing
        {
            store.put(&m, model, &[vectors[&m.uuid].clone()]).unwrap();
        }
        let words = Arc::new(Words {
            model,
            on: true.into(),
        });
        h.server.set_search(words.clone());
        (h, words)
    }

    fn ids(body: &Value) -> Vec<u128> {
        let items = body["items"].as_array().unwrap();
        let id = |i: &Value| Uuid::parse_str(i["id"].as_str().unwrap()).unwrap();
        items.iter().map(|i| id(i).as_u128()).collect()
    }

    fn event(n: u128) -> String {
        Uuid::from_u128(n).hyphenated().to_string()
    }

    #[tokio::test]
    async fn best_first_and_filters_go_together() {
        let (h, _) = seeded().await;
        for (query, expected) in [
            ("q=van".to_owned(), vec![1, 2, 3, 4, 5]),
            ("q=%20dog%20".into(), vec![6]),
            (format!("q=van&cameras={CAM_B}"), vec![2, 4]),
            (
                format!("q=van&cameras={CAM_A}&classes=3&start_us=170000000&end_us=290000000"),
                vec![3],
            ),
            ("q=van&classes=18".into(), vec![]),
            ("q=van&kinds=motion".into(), vec![]),
            // Not the event itself, and nothing far from it.
            (format!("similar_to={}", event(1)), vec![2, 3, 4, 5]),
        ] {
            let (status, body) = h.get_owner(&format!("/v0/incidents/search?{query}")).await;
            assert_eq!(status, 200, "{query}: {body}");
            assert_eq!(ids(&body), expected, "{query}");
            assert_eq!(body["total"], expected.len(), "{query}");
            assert_eq!(body["searched_from_us"], 7);
        }
    }

    #[tokio::test]
    async fn a_camera_without_playback_changes_nothing() {
        let (h, _) = seeded().await;
        let grant = |camera, playback| PutGrant {
            camera_id: id(camera),
            live: true,
            playback,
            sound: false,
            talk: false,
        };
        let token = h
            .issue_viewer_token(vec![grant(CAM_A, true), grant(CAM_B, false)])
            .await;
        let get = async |q: String| {
            h.get_bearer(&token, &format!("/v0/incidents/search?{q}"))
                .await
        };
        let (status, body) = get("q=van&limit=1".into()).await;
        assert_eq!(
            (status, ids(&body), &body["total"]),
            (200, vec![1], &3.into())
        );
        let cursor = body["next_cursor"].as_str().unwrap();
        // Nobody else can go on with that search.
        let next = format!("q=van&limit=1&cursor={cursor}");
        let (status, _) = h.get_owner(&format!("/v0/incidents/search?{next}")).await;
        assert_eq!(status, 400);
        assert_eq!(ids(&get(next).await.1), [3]);
        assert_eq!(
            ids(&get(format!("similar_to={}", event(1))).await.1),
            [3, 5]
        );
        let hidden = get(format!("similar_to={}", event(2))).await;
        let missing = get(format!("similar_to={}", event(99))).await;
        assert_eq!((hidden.0, &hidden.1["code"]), (404, &"not_found".into()));
        assert_eq!((missing.0, &missing.1["code"]), (404, &"not_found".into()));
        assert_eq!(get(format!("q=van&cameras={CAM_B}")).await.0, 404);
    }

    #[tokio::test]
    async fn pages_neither_repeat_nor_skip() {
        let (h, _) = seeded().await;
        let first = "/v0/incidents/search?q=van&limit=2";
        let (_, body) = h.get_owner(first).await;
        assert_eq!((ids(&body), &body["total"]), (vec![1, 2], &5.into()));
        // An event deleted between two pages is left out, and moves no other.
        delete_event(&h, 3);
        let next =
            |body: &Value| format!("{first}&cursor={}", body["next_cursor"].as_str().unwrap());
        let (_, body) = h.get_owner(&next(&body)).await;
        assert_eq!((ids(&body), &body["total"]), (vec![4], &5.into()));
        let third = next(&body);
        let (_, last) = h.get_owner(&third).await;
        assert_eq!((ids(&last), &last["next_cursor"]), (vec![5], &Value::Null));

        let changed = third.replace("q=van", "q=dog");
        let (status, body) = h.get_owner(&changed).await;
        assert_eq!((status, &body["code"]), (400, &"invalid_cursor".into()));
        // Eight newer searches put this one out.
        for _ in 0..KEPT_EACH {
            h.get_owner(first).await;
        }
        let (status, body) = h.get_owner(&third).await;
        assert_eq!((status, &body["code"]), (410, &"expired".into()));
    }

    /// A search for events like one on camera B, over camera A alone, ends with the access to B.
    #[tokio::test]
    async fn losing_the_camera_of_similar_to_ends_the_search() {
        let (h, _) = seeded().await;
        let grant = |camera| PutGrant {
            camera_id: id(camera),
            live: true,
            playback: true,
            sound: false,
            talk: false,
        };
        let token = h.issue_viewer_token(vec![grant(CAM_A), grant(CAM_B)]).await;
        let ask = format!(
            "/v0/incidents/search?similar_to={}&cameras={CAM_A}&limit=1",
            event(2)
        );
        let (status, body) = h.get_bearer(&token, &ask).await;
        assert_eq!((status, &body["total"]), (200, &3.into()), "{body}");
        let next = format!("{ask}&cursor={}", body["next_cursor"].as_str().unwrap());
        assert_eq!(h.get_bearer(&token, &next).await.0, 200);
        h.put_viewer_grants(vec![grant(CAM_A)]).await;
        let (status, body) = h.get_bearer(&token, &next).await;
        assert_eq!((status, &body["code"]), (410, &"expired".into()));
        assert_eq!(h.get_bearer(&token, &ask).await.0, 404);
    }

    fn delete_event(h: &Harness, n: u128) {
        let db = rusqlite::Connection::open(h.dir.path().join("analysis.sqlite")).unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        let uuid = Uuid::from_u128(n);
        db.execute("DELETE FROM incidents WHERE uuid = ?1", [uuid.as_bytes()])
            .unwrap();
    }

    #[tokio::test]
    async fn an_area_goes_with_the_words() {
        let (h, _) = seeded().await;
        let area = "area=0.5,0.5,0.7,0.5,0.7,0.9,0.5,0.9";
        // Event 3 is the only one with a track, which stands in the area for its last second.
        let (track, at) = (Uuid::from_u128(33), 180 * SEC);
        let row = |end| make_track(track, h.run_id, CAM_A, at, at + SEC, end);
        let rect = sw_geom::Rect::new(0.55, 0.5, 0.1, 0.3).unwrap();
        let sample = |at| SampleRow::from_box(at, rect, 0.8, true, false);
        let mut event = make_incident(
            Uuid::from_u128(3),
            h.run_id,
            CAM_A,
            "object",
            at,
            Some(at + SEC),
            at,
            at + SEC,
            vec![(3, 1)],
            vec![],
        );
        event.tracks = vec![track];
        let reader = h.store.lock().unwrap().reader().unwrap();
        let stored = reader.incident(event.uuid).unwrap().unwrap();
        event.snapshot = stored.row.snapshot;
        let samples = vec![sample(at), sample(at + SEC)];
        h.apply(vec![
            WriteOp::Track(row(None)),
            WriteOp::Samples { track, samples },
            WriteOp::Track(row(Some(at + SEC))),
            WriteOp::Incident(event),
        ]);
        let get = async |q: String| h.get_owner(&format!("/v0/incidents/search?{q}")).await;
        let (status, body) = get(format!("q=van&cameras={CAM_A}&{area}")).await;
        assert_eq!((status, ids(&body)), (200, vec![3]), "{body}");
        assert_eq!(body["total"], 1);
        assert_eq!(body["items"][0]["area_us"], at + SEC);
        let (_, all) = get(format!("q=van&cameras={CAM_A}")).await;
        assert!(all["items"][0].get("area_us").is_none());
        let (status, body) = get(format!("q=van&{area}")).await;
        assert_eq!((status, &body["code"]), (400, &"malformed".into()));
        // The pages of one area are not another's.
        let (_, body) = get(format!("q=van&cameras={CAM_A}&limit=1")).await;
        let cursor = body["next_cursor"].as_str().unwrap();
        let (status, body) = get(format!(
            "q=van&cameras={CAM_A}&limit=1&{area}&cursor={cursor}"
        ))
        .await;
        assert_eq!((status, &body["code"]), (400, &"invalid_cursor".into()));
    }

    #[tokio::test]
    async fn refusals_and_the_capability() {
        let (h, words) = seeded().await;
        let listed = async || {
            let (_, info) = h.get_owner("/v0/info").await;
            let all = info["capabilities"].as_array().unwrap().clone();
            all.contains(&sw_api::INCIDENTS_SEARCH.into())
        };
        assert!(listed().await);
        let long = "secretword".repeat(21);
        for (query, status, code) in [
            (String::new(), 400, "malformed"),
            ("q=%20".into(), 400, "malformed"),
            (format!("q={long}"), 400, "malformed"),
            (format!("q=van&similar_to={}", event(1)), 400, "malformed"),
            ("q=van&cursor=x".into(), 400, "invalid_cursor"),
            ("q=van&limit=0".into(), 422, "invalid_value"),
            (format!("similar_to={}", event(7)), 409, "not_searchable"),
            // The model can't make a vector of it.
            ("q=secretword".into(), 503, "search_unavailable"),
        ] {
            let (got, body) = h.get_owner(&format!("/v0/incidents/search?{query}")).await;
            assert_eq!((got, &body["code"]), (status, &code.into()), "{query}");
            assert!(!body.to_string().contains("secretword"));
        }
        words.on.store(false, std::sync::atomic::Ordering::Relaxed);
        let (status, body) = h.get_owner("/v0/incidents/search?q=van").await;
        assert_eq!((status, &body["code"]), (503, &"search_unavailable".into()));
        assert!(!listed().await);
    }
}
