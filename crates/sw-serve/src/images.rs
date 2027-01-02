//! HTTP handlers for the Analysis v1 image endpoints (`GET /snapshots/{id}`, `GET /cameras/{id}/picture`, and `GET /cameras/{id}/pictures`).
//!
//! Undecided-input behaviour chosen to keep API invariants:
//! - `GET /cameras/{id}/picture` validates `width` as a positive integer (`400 malformed` if it does not parse, `422 invalid_value` if `0`) and returns the camera's single stored preview rendition without re-encoding for any valid positive `width`.
//! - The `ETag` of `GET /cameras/{id}/picture` uses the served picture's timestamp `StoredImage::at_us` (matching `X-Picture-Us`), stored width `StoredImage::width`, and the first 8 bytes (16 lowercase hex digits) of the SHA-256 of its bytes, formatted as `"<camera id>.<at_us>.<served width>.<hash>"`, so revalidation against a later nearer preview or rewritten preview bytes does not falsely return 304.
//! - `GET /cameras/{id}/pictures` sets `Cache-Control: private, no-cache` on both 200 and 304 responses so private caches may revalidate with `If-None-Match` without caching stale lists, and treats `[start_us, end_us]` as inclusive at both ends to match [`sw_analysis_store::StoreReader::preview_times`].
//! - A 304 response for `GET /cameras/{id}/picture` carries `X-Picture-Us` alongside `ETag` and `Cache-Control`, and no body.
//! - `GET /snapshots/{id}?crop=subject` serves the snapshot's subject crop under the same width rule (one stored width in v1, so any width gets it), `404 not_found` when the snapshot has none, with the `ETag` `"<id>.subject.<served width>"` so it never matches a whole-picture rendition of the same width; any other `crop` value answers `400 malformed`.
//! - A requested `width` larger than `u16::MAX` (within `Uint`) on `GET /snapshots/{id}` returns the largest stored rendition; `width` or `tolerance_us` negative or non-integer answers `400 malformed`, and `limit` above `u16::MAX` answers `400 malformed` (matching `PageQuery` and `IncidentsQuery`), while `0` or `501..=65535` answers `422 invalid_value`.
//! - Unknown query parameters are ignored; `If-None-Match` uses RFC 9110 §13.1.2 weak comparison (matching after an optional `W/` or `w/` prefix), and a non-UTF-8 `If-None-Match` header value does not match our ASCII ETag and answers with the full 200 response.

use crate::{
    Shared,
    analysis::{
        CallerAccess, get_routes, map_store_error, parse_path_uuid, require_camera_playback,
        time_us_clamped,
    },
    http::Proof,
};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};
use std::{fmt::Write, sync::Arc};
use sw_analysis_store::{StoredImage, TimedStillEntry};
use sw_api::{
    Id, Page, PictureQuery, Pictures, PicturesQuery, SnapshotCrop, SnapshotImageQuery, TimeUs,
    TimedStill, TimedStillNearestQuery, TimedStillsQuery,
};
use sw_control::{Error, Result};

const SNAPSHOT_CACHE_CONTROL: &str = "private, max-age=31536000, immutable";
const PICTURE_EXACT_CACHE_CONTROL: &str = "private, max-age=604800";
const PICTURE_NEAREST_CACHE_CONTROL: &str = "private, no-cache";
const PICTURES_CACHE_CONTROL: &str = "private, no-cache";
const X_PICTURE_US: HeaderName = HeaderName::from_static("x-picture-us");
/// The part of a notification's picture that it is about, for its small thumbnail.
const X_SUBJECT_REGION: HeaderName = HeaderName::from_static("x-subject-region");
const X_STILL_US: HeaderName = HeaderName::from_static("x-still-us");
const X_SNAPSHOT_RENDITION: HeaderName = HeaderName::from_static("x-snapshot-rendition");

const DEFAULT_PICTURE_TOLERANCE_US: u64 = 15_000_000;
const MAX_PICTURE_TOLERANCE_US: u64 = 300_000_000;
const DEFAULT_PICTURES_LIMIT: u16 = 500;
const MAX_PICTURES_LIMIT: u16 = 500;
const DEFAULT_TIMED_STILLS_LIMIT: u16 = 50;
const MAX_TIMED_STILLS_LIMIT: u16 = 500;
/// Fallback nearest-still search window (60 s, the widest valid cadence) when timed stills are currently turned off on
/// a camera that still holds previously captured stills.
const FALLBACK_TIMED_STILLS_TOLERANCE_US: i64 = 60_000_000;

/// A snapshot request's query: the width to serve (`None` for the largest), whether the subject crop was asked for, and
/// whether the width asked is above the snapshot's own widths (a main-stream rendition).
struct SnapshotAsk {
    width: Option<u16>,
    subject: bool,
    above: bool,
}

fn parse_snapshot_query(query: &str) -> Result<SnapshotAsk> {
    let q: SnapshotImageQuery =
        serde_urlencoded::from_str(query).map_err(|_| Error::Rule("malformed"))?;
    let subject = q.crop == Some(SnapshotCrop::Subject);
    match q.width.map(u64::from) {
        Some(0) => Err(Error::Rule("invalid_value")),
        Some(w) => Ok(SnapshotAsk {
            width: u16::try_from(w).ok(),
            subject,
            above: w > u64::from(crate::renditions::STORED_ABOVE),
        }),
        None => Ok(SnapshotAsk {
            width: None,
            subject,
            above: false,
        }),
    }
}

fn trim_ows(s: &str) -> &str {
    s.trim_matches([' ', '\t'])
}

/// RFC 9110 §13.1.2 weak comparison over one `If-None-Match` field value.
fn etag_list_weak_matches(raw: &str, etag: &str) -> bool {
    let trimmed = trim_ows(raw);
    if trimmed == "*" {
        return true;
    }
    let mut rest = trimmed;
    while !rest.is_empty() {
        rest = rest.trim_start_matches([' ', '\t', ',']);
        if rest.is_empty() {
            break;
        }
        let tag_rest = rest
            .strip_prefix("W/")
            .or_else(|| rest.strip_prefix("w/"))
            .unwrap_or(rest);
        if let Some(after_open) = tag_rest.strip_prefix('"') {
            if let Some(close) = after_open.find('"') {
                let end_of_tag = 1usize.saturating_add(close).saturating_add(1);
                let candidate = tag_rest.get(..end_of_tag).unwrap_or("");
                let tail = tag_rest.get(end_of_tag..).unwrap_or("");
                let (after_tag, next) = match tail.find(',') {
                    Some(comma) => (
                        tail.get(..comma).unwrap_or(""),
                        tail.get(comma.saturating_add(1)..).unwrap_or(""),
                    ),
                    None => (tail, ""),
                };
                if trim_ows(after_tag).is_empty() && candidate == etag {
                    return true;
                }
                rest = next;
                continue;
            }
            break;
        }
        rest = match rest.find(',') {
            Some(comma) => rest.get(comma.saturating_add(1)..).unwrap_or(""),
            None => "",
        };
    }
    false
}

fn if_none_match_weak(headers: &HeaderMap, etag: &str) -> bool {
    headers.get_all(header::IF_NONE_MATCH).iter().any(|value| {
        value
            .to_str()
            .is_ok_and(|raw| etag_list_weak_matches(raw, etag))
    })
}

fn sha256_hex_prefix(body: &[u8], byte_len: usize) -> String {
    let digest = Sha256::digest(body);
    let mut out = String::with_capacity(byte_len.saturating_mul(2));
    for byte in digest.iter().take(byte_len) {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn body_sha256_etag(body: &[u8]) -> String {
    format!("\"{}\"", sha256_hex_prefix(body, 16))
}

fn build_not_modified(
    etag: &str,
    cache_control: &'static str,
    picture_us: Option<i64>,
) -> Result<Response> {
    let etag_val = HeaderValue::from_str(etag).map_err(|_| Error::Unavailable)?;
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::NOT_MODIFIED;
    let headers = response.headers_mut();
    headers.insert(header::ETAG, etag_val);
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    if let Some(at_us) = picture_us {
        headers.insert(X_PICTURE_US, HeaderValue::from(at_us));
    }
    Ok(response)
}

fn build_image_response(
    img: StoredImage,
    etag: &str,
    cache_control: &'static str,
    picture_us: Option<i64>,
) -> Result<Response> {
    let content_type = HeaderValue::from_str(&img.media_type).map_err(|_| Error::Unavailable)?;
    let etag_val = HeaderValue::from_str(etag).map_err(|_| Error::Unavailable)?;
    let len = img.bytes.len();
    let mut response = Response::new(Body::from(img.bytes));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    headers.insert(header::ETAG, etag_val);
    if let Some(at_us) = picture_us {
        headers.insert(X_PICTURE_US, HeaderValue::from(at_us));
    }
    Ok(response)
}

fn build_pictures_response(body: Vec<u8>, etag: &str) -> Result<Response> {
    let etag_val = HeaderValue::from_str(etag).map_err(|_| Error::Unavailable)?;
    let len = body.len();
    let mut response = Response::new(Body::from(body));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(PICTURES_CACHE_CONTROL),
    );
    headers.insert(header::ETAG, etag_val);
    Ok(response)
}

/// `GET /v0/snapshots/{id}`
pub(crate) async fn snapshot(
    s: Arc<Shared>,
    proof: Proof,
    raw_id: &str,
    query: &str,
    headers: &HeaderMap,
) -> Result<Response> {
    let parsed = parse_path_uuid(raw_id);
    let access = s
        .read({
            let proof = proof.clone();
            move |c| proof.read_only(c, |a| CallerAccess::from_authorized(a))
        })
        .await?;
    let (id, uuid) = parsed?;
    let routes = get_routes(&s)?;
    // The snapshot's camera comes from the database, and the caller's grant is checked on it before any picture is read,
    // so an unknown snapshot and a hidden one answer the same, whatever the image directory does;
    // a malformed query is told only to a caller who may see the snapshot.
    let lookup = routes.clone();
    let camera = s
        .run_read(move || -> Result<Option<String>> {
            let reader = (lookup.reader)().map_err(map_store_error)?;
            reader.snapshot_camera(uuid).map_err(map_store_error)
        })
        .await?;
    let Some(camera) = camera else {
        return Err(Error::Rule("not_found"));
    };
    if !access.allows_camera_str(&camera) {
        return Err(Error::Rule("not_found"));
    }
    let SnapshotAsk {
        width,
        subject,
        above,
    } = parse_snapshot_query(query)?;
    if !(routes.images_ready)() {
        return Err(Error::Unavailable);
    }
    let read = routes.clone();
    let mut img = s
        .run_picture_read(move || -> Result<StoredImage> {
            let reader = (read.reader)().map_err(map_store_error)?;
            if subject {
                reader.snapshot_subject_image(uuid)
            } else {
                reader.snapshot_image(uuid, width)
            }
            .map_err(map_store_error)?
            .ok_or(Error::Rule("not_found"))
        })
        .await;
    // A width above the snapshot's own asks for its main-stream rendition, where the server makes them: made
    // now when it can be within a short wait, otherwise the largest stored width at once, saying why.
    let mut missing = None;
    if let Ok(ref current) = img
        && !subject
        && above
        && current.width <= crate::renditions::STORED_ABOVE
        && s.renditions.available(&s)
    {
        match rendition(&s, &proof, uuid, &current.camera).await {
            Ok(Ok(())) => {
                img = s
                    .run_picture_read(move || -> Result<StoredImage> {
                        let reader = (routes.reader)().map_err(map_store_error)?;
                        reader
                            .snapshot_image(uuid, width)
                            .map_err(map_store_error)?
                            .ok_or(Error::Rule("not_found"))
                    })
                    .await;
            }
            Ok(Err(why)) => missing = Some(why),
            Err(err) => img = Err(err),
        }
    }
    // The playback grant is checked again as the last awaited step before choosing any response:
    // a caller whose playback was withdrawn at any point gets the same 404 as an unknown snapshot, whatever the
    // picture read returned (including a failed read and the 304 path).
    let again = s
        .read({
            let proof = proof.clone();
            move |c| proof.read_only(c, |a| CallerAccess::from_authorized(a))
        })
        .await?;
    if !again.allows_camera_str(&camera) {
        return Err(Error::Rule("not_found"));
    }
    let img = img?;
    // Only an answer whose bytes can never change for this URL is immutable:
    // the subject crop, or an explicit width at or below the served original width (<= 640), which a rendition can
    // never replace and a later day's pack repair cannot remove. Every other answer (no width, a width past the
    // served original, or a rendition above 640 which repair can remove and a later ask can regenerate) revalidates
    // with a byte-derived ETag (`"<id>.<width>.<sha256-prefix>"`), so a replacement of the same width never gets a
    // false 304.
    let fixed = subject
        || (img.width <= crate::renditions::STORED_ABOVE && width.is_some_and(|w| img.width >= w));
    let etag = if subject {
        format!("\"{}.subject.{}\"", id.as_str(), img.width)
    } else if fixed {
        format!("\"{}.{}\"", id.as_str(), img.width)
    } else {
        let hash = sha256_hex_prefix(&img.bytes, 8);
        format!("\"{}.{}.{}\"", id.as_str(), img.width, hash)
    };
    // A rendition is served as `main`; an answer without the rendition asked for says why and is revalidated each
    // time, so a browser asks again rather than keep it for good.
    let said = if !subject && img.width > crate::renditions::STORED_ABOVE {
        Some("main")
    } else {
        missing.map(crate::renditions::Missing::header)
    };
    let cache = if missing.is_none() && fixed {
        SNAPSHOT_CACHE_CONTROL
    } else {
        PICTURE_NEAREST_CACHE_CONTROL
    };
    let mut response = if if_none_match_weak(headers, &etag) {
        build_not_modified(&etag, cache, None)?
    } else {
        build_image_response(img, &etag, cache, None)?
    };
    if let Some(said) = said {
        response
            .headers_mut()
            .insert(X_SNAPSHOT_RENDITION, HeaderValue::from_static(said));
    }
    Ok(response)
}

/// Largest notification picture served.
const MAX_NOTIFICATION_PICTURE: usize = 1024 * 1024;

/// `GET /v0/apple-push/pictures/{delivery}`: the picture of one Apple notification, for the ticket sealed into it. The
/// ticket is checked before the picture store is touched, and again once the picture is read, as for a snapshot. Every
/// refusal is the same 404.
pub(crate) async fn notification(
    s: Arc<Shared>,
    source: String,
    delivery: &str,
    ticket: &str,
) -> Result<Response> {
    let check = || {
        let (shared, source) = (s.clone(), source.clone());
        let (delivery, ticket) = (delivery.to_owned(), ticket.to_owned());
        s.read(move |c| {
            let keys = || match shared.apple_keys.get() {
                Some(keys) => Ok(keys),
                None => {
                    let keys = sw_control::apple_push::Keys::open(&shared.data)?;
                    Ok(shared.apple_keys.get_or_init(|| keys))
                }
            };
            c.apple_picture(keys, &delivery, &ticket, &source)
        })
    };
    let missing = || Error::Rule("not_found");
    let picture = check().await?;
    let routes = get_routes(&s).map_err(|_| missing())?;
    if !(routes.images_ready)() {
        return Err(missing());
    }
    let image = s
        .run_picture_read(move || {
            let reader = (routes.reader)().map_err(map_store_error)?;
            if picture.subject {
                let image = reader
                    .snapshot_subject_image(picture.snapshot)
                    .map_err(map_store_error)?;
                return Ok(image.map(|image| (image, None)));
            }
            // A notification opens to the width of a phone, so not the 320-wide still the channels attach.
            let image = reader
                .snapshot_image(picture.snapshot, Some(640))
                .map_err(map_store_error)?;
            // The picture goes out without it rather than not at all.
            let boxes = reader.snapshot_boxes(picture.snapshot).unwrap_or_default();
            let region = boxes.and_then(|boxes| around(&boxes)).or_else(|| {
                let crop = reader.snapshot_subject_region(picture.snapshot);
                crop.unwrap_or_default().map(unpadded)
            });
            Ok(image.map(|image| (image, region)))
        })
        .await;
    check().await?;
    let (image, region) = match image {
        Err(busy @ Error::Rule("rate_limited")) => return Err(busy),
        Ok(Some((image, region))) if image.bytes.len() <= MAX_NOTIFICATION_PICTURE => {
            (image, region)
        }
        _ => return Err(missing()),
    };
    let content_type = HeaderValue::from_str(&image.media_type).map_err(|_| missing())?;
    let region = region
        .map(|[x, y, w, h]| format!("{x:.4}, {y:.4}, {w:.4}, {h:.4}"))
        .and_then(|region| HeaderValue::from_str(&region).ok())
        .map(|region| [(X_SUBJECT_REGION, region)]);
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_LENGTH, image.bytes.len().into()),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        region,
        image.bytes,
    )
        .into_response())
}

/// The smallest part of a picture that holds the boxes stored with it (16-bit fractions), as `[x, y, width, height]` in
/// fractions: those active at that moment, or all when none is. As the subject crop, without its room around them.
fn around(boxes: &str) -> Option<[f64; 4]> {
    #[derive(serde::Deserialize)]
    struct Stored {
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        #[serde(default)]
        active: bool,
    }
    let mut boxes: Vec<Stored> = serde_json::from_str(boxes).ok()?;
    if boxes.iter().any(|b| b.active) {
        boxes.retain(|b| b.active);
    }
    let left = boxes.iter().map(|b| b.x).min()?;
    let top = boxes.iter().map(|b| b.y).min()?;
    let right = boxes.iter().map(|b| b.x.saturating_add(b.width)).max()?;
    let bottom = boxes.iter().map(|b| b.y.saturating_add(b.height)).max()?;
    Some([left, top, right - left, bottom - top].map(|v| f64::from(v) / f64::from(u16::MAX)))
}

/// A subject crop's region without the room it has on each side, a sixth of it at least.
fn unpadded([x, y, w, h]: [f64; 4]) -> [f64; 4] {
    [x + w / 6.0, y + h / 6.0, w * 2.0 / 3.0, h * 2.0 / 3.0]
}

/// Asks for the main-stream rendition of snapshot `uuid` on `camera`: `Ok(Ok(()))` once it is stored, within
/// [`crate::renditions::WAIT`] when this ask started it, or `Ok(Err(..))` with why there is none to serve now.
async fn rendition(
    s: &Arc<Shared>,
    proof: &Proof,
    uuid: uuid::Uuid,
    camera: &str,
) -> Result<std::result::Result<(), crate::renditions::Missing>> {
    use crate::renditions::{Asked, Missing, Outcome};
    let camera = Id::try_from(camera.to_owned()).map_err(|_| Error::Rule("not_found"))?;
    let proof = proof.clone();
    // The stream is resolved under the playback grant, never live alone.
    let name = s
        .read(move |c| {
            proof.read_only(c, |a| {
                require_camera_playback(a, &camera)?;
                a.archive_name(&camera)
            })
        })
        .await?;
    let stream = sw_media::StreamKey::new(&name, sw_media::StreamKind::Main)
        .map_err(|_| Error::Unavailable)?;
    let worker = s.clone();
    let mut told = match s
        .renditions
        .ask(uuid, stream, tokio::time::Instant::now(), |job| {
            tokio::spawn(crate::renditions::work(worker, job));
        }) {
        Asked::Known(missing) => return Ok(Err(missing)),
        Asked::Pending => return Ok(Err(Missing::Pending)),
        Asked::Started(told) => told,
    };
    let outcome = tokio::time::timeout(crate::renditions::WAIT, told.wait_for(Option::is_some))
        .await
        .ok()
        .and_then(|r| r.ok().and_then(|o| *o));
    Ok(match outcome {
        Some(Outcome::Made) => Ok(()),
        Some(Outcome::Not(missing)) => Err(missing),
        None => Err(Missing::Pending),
    })
}

/// `GET /v0/cameras/{id}/picture`
pub(crate) async fn picture(
    s: Arc<Shared>,
    proof: Proof,
    raw_camera: &str,
    query: &str,
    headers: &HeaderMap,
) -> Result<Response> {
    let parsed = Id::try_from(raw_camera.to_owned()).ok();
    let camera_for_auth = parsed.clone();
    s.read(move |c| {
        proof.read_only(c, |a| match &camera_for_auth {
            Some(id) => require_camera_playback(a, id),
            None => Ok(()),
        })
    })
    .await?;
    let camera_id = parsed.ok_or(Error::Rule("malformed"))?;
    let q: PictureQuery =
        serde_urlencoded::from_str(query).map_err(|_| Error::Rule("malformed"))?;
    if let Some(width) = q.width
        && u64::from(width) == 0
    {
        return Err(Error::Rule("invalid_value"));
    }
    let tolerance_u64 = q
        .tolerance_us
        .map(u64::from)
        .unwrap_or(DEFAULT_PICTURE_TOLERANCE_US);
    if tolerance_u64 > MAX_PICTURE_TOLERANCE_US {
        return Err(Error::Rule("invalid_value"));
    }
    let tolerance_us = i64::try_from(tolerance_u64).map_err(|_| Error::Rule("invalid_value"))?;
    let at_us = i64::from(q.at_us);
    let routes = get_routes(&s)?;
    // Only while the image directory held the store's marker at the last look.
    if !(routes.images_ready)() {
        return Err(Error::Unavailable);
    }
    let camera_str = camera_id.as_str().to_owned();
    let img = s
        .run_picture_read(move || -> Result<StoredImage> {
            let reader = (routes.reader)().map_err(map_store_error)?;
            reader
                .preview_at(&camera_str, at_us, tolerance_us)
                .map_err(map_store_error)?
                .ok_or(Error::Rule("not_found"))
        })
        .await?;
    let served_at_us = img.at_us;
    let hash = sha256_hex_prefix(&img.bytes, 8);
    let etag = format!(
        "\"{}.{}.{}.{}\"",
        camera_id.as_str(),
        served_at_us,
        img.width,
        hash
    );
    let cache_control = if served_at_us == at_us {
        PICTURE_EXACT_CACHE_CONTROL
    } else {
        PICTURE_NEAREST_CACHE_CONTROL
    };
    if if_none_match_weak(headers, &etag) {
        return build_not_modified(&etag, cache_control, Some(served_at_us));
    }
    build_image_response(img, &etag, cache_control, Some(served_at_us))
}

/// `GET /v0/cameras/{id}/pictures`
pub(crate) async fn pictures(
    s: Arc<Shared>,
    proof: Proof,
    raw_camera: &str,
    query: &str,
    headers: &HeaderMap,
) -> Result<Response> {
    let parsed = Id::try_from(raw_camera.to_owned()).ok();
    let camera_for_auth = parsed.clone();
    s.read(move |c| {
        proof.read_only(c, |a| match &camera_for_auth {
            Some(id) => require_camera_playback(a, id),
            None => Ok(()),
        })
    })
    .await?;
    let camera_id = parsed.ok_or(Error::Rule("malformed"))?;
    let q: PicturesQuery =
        serde_urlencoded::from_str(query).map_err(|_| Error::Rule("malformed"))?;
    let start_us = i64::from(q.start_us);
    let end_us = i64::from(q.end_us);
    if end_us <= start_us {
        return Err(Error::Rule("invalid_value"));
    }
    let limit = q.limit.unwrap_or(DEFAULT_PICTURES_LIMIT);
    if !(1..=MAX_PICTURES_LIMIT).contains(&limit) {
        return Err(Error::Rule("invalid_value"));
    }
    let routes = get_routes(&s)?;
    let camera_str = camera_id.as_str().to_owned();
    let times = s
        .run_read(move || -> Result<Vec<i64>> {
            let reader = (routes.reader)().map_err(map_store_error)?;
            reader
                .preview_times(&camera_str, start_us, end_us, u32::from(limit))
                .map_err(map_store_error)
        })
        .await?;
    let times_us = times.into_iter().map(time_us_clamped).collect();
    let body = serde_json::to_vec(&Pictures { times_us }).map_err(|_| Error::Unavailable)?;
    let etag = body_sha256_etag(&body);
    if if_none_match_weak(headers, &etag) {
        return build_not_modified(&etag, PICTURES_CACHE_CONTROL, None);
    }
    build_pictures_response(body, &etag)
}

fn build_timed_still_not_modified(
    etag: &str,
    cache_control: &'static str,
    still_us: i64,
) -> Result<Response> {
    let etag_val = HeaderValue::from_str(etag).map_err(|_| Error::Unavailable)?;
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::NOT_MODIFIED;
    let headers = response.headers_mut();
    headers.insert(header::ETAG, etag_val);
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    headers.insert(X_STILL_US, HeaderValue::from(still_us));
    Ok(response)
}

fn build_timed_still_response(
    img: StoredImage,
    etag: &str,
    cache_control: &'static str,
) -> Result<Response> {
    let still_us = img.at_us;
    let content_type = HeaderValue::from_str(&img.media_type).map_err(|_| Error::Unavailable)?;
    let etag_val = HeaderValue::from_str(etag).map_err(|_| Error::Unavailable)?;
    let len = img.bytes.len();
    let mut response = Response::new(Body::from(img.bytes));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    headers.insert(header::ETAG, etag_val);
    headers.insert(X_STILL_US, HeaderValue::from(still_us));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

/// `GET /v0/cameras/{id}/stills?from=&to=&limit=&cursor=`
pub(crate) async fn timed_stills_list(
    s: Arc<Shared>,
    proof: Proof,
    raw_camera: &str,
    query: &str,
) -> Result<Response> {
    let parsed = Id::try_from(raw_camera.to_owned()).ok();
    let Some(camera_id) = parsed else {
        s.read(move |c| proof.read_only(c, |_| Ok(()))).await?;
        return Err(Error::Rule("malformed"));
    };
    let q: TimedStillsQuery = match serde_urlencoded::from_str(query) {
        Ok(q) => q,
        Err(_) => {
            let auth_cam = camera_id.clone();
            s.read(move |c| proof.read_only(c, |a| require_camera_playback(a, &auth_cam)))
                .await?;
            return Err(Error::Rule("malformed"));
        }
    };
    let from_us = i64::from(q.from);
    let to_us = i64::from(q.to);
    let limit = q.limit.unwrap_or(DEFAULT_TIMED_STILLS_LIMIT);
    let page = Arc::new(sw_control::recording::TimedStillsPage {
        from: from_us,
        to: to_us,
        limit: u32::from(limit),
    });
    let auth_proof = proof.clone();
    let auth_cam = camera_id.clone();
    let bound = page.clone();
    let cursor = q.cursor.clone();
    let (start_us, expires) = s
        .read(move |c| {
            auth_proof.read_only(c, |a| {
                let start = a.timed_stills_start(&auth_cam, &bound, cursor.as_deref())?;
                if to_us <= from_us || !(1..=MAX_TIMED_STILLS_LIMIT).contains(&limit) {
                    return Err(Error::Rule("invalid_value"));
                }
                Ok(start)
            })
        })
        .await?;
    let routes = get_routes(&s)?;
    let timed_reader = routes.timed_reader.clone().ok_or(Error::Unavailable)?;
    let camera_str = camera_id.as_str().to_owned();
    let read_res = s
        .run_read(move || -> Result<(Vec<TimedStillEntry>, bool)> {
            let reader = (timed_reader)().map_err(map_store_error)?;
            reader
                .timed_stills_range(&camera_str, start_us, to_us, u32::from(limit))
                .map_err(map_store_error)
        })
        .await;
    let next_from = read_res
        .as_ref()
        .ok()
        .and_then(|(entries, has_more)| (*has_more).then(|| entries.last()).flatten())
        .map(|last| last.at_us.saturating_add(1));
    // Recheck playback grant as the last awaited step before returning any result or error.
    let next_cursor = s
        .read(move |c| {
            proof.read_only(c, |a| {
                require_camera_playback(a, &camera_id)?;
                match next_from {
                    Some(next_from) => a
                        .timed_stills_cursor(&camera_id, &page, next_from, expires)
                        .map(Some),
                    None => Ok(None),
                }
            })
        })
        .await?;
    let (entries, _) = read_res?;
    let items: Vec<TimedStill> = entries
        .into_iter()
        .map(|entry| TimedStill {
            time_us: time_us_clamped(entry.at_us),
            width: entry.width,
            height: entry.height,
        })
        .collect();
    let body = serde_json::to_vec(&Page { items, next_cursor }).map_err(|_| Error::Unavailable)?;
    let len = body.len();
    let mut response = Response::new(Body::from(body));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(PICTURES_CACHE_CONTROL),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

/// `GET /v0/cameras/{id}/stills/{time_us}`
pub(crate) async fn timed_still_get(
    s: Arc<Shared>,
    proof: Proof,
    raw_camera: &str,
    raw_time: &str,
    headers: &HeaderMap,
) -> Result<Response> {
    let parsed = Id::try_from(raw_camera.to_owned()).ok();
    let camera_for_auth = parsed.clone();
    let auth_proof = proof.clone();
    s.read(move |c| {
        auth_proof.read_only(c, |a| match &camera_for_auth {
            Some(id) => require_camera_playback(a, id),
            None => Ok(()),
        })
    })
    .await?;
    let camera_id = parsed.ok_or(Error::Rule("malformed"))?;
    let time_us = (!raw_time.is_empty() && raw_time.bytes().all(|b| b.is_ascii_digit()))
        .then(|| raw_time.parse::<i64>().ok())
        .flatten()
        .and_then(|v| TimeUs::try_from(v).ok())
        .ok_or(Error::Rule("malformed"))?;
    let at_us = i64::from(time_us);
    let routes = get_routes(&s)?;
    let timed_reader = routes.timed_reader.clone().ok_or(Error::Unavailable)?;
    if !(routes.images_ready)() {
        return Err(Error::Unavailable);
    }
    let camera_str = camera_id.as_str().to_owned();
    let read_res = s
        .run_picture_read(move || -> Result<StoredImage> {
            let reader = (timed_reader)().map_err(map_store_error)?;
            reader
                .timed_still_at(&camera_str, at_us)
                .map_err(map_store_error)?
                .ok_or(Error::Rule("not_found"))
        })
        .await;
    // Recheck playback grant as the last awaited step before choosing 200, 304, or the read error.
    let recheck_cam = camera_id.clone();
    s.read(move |c| proof.read_only(c, |a| require_camera_playback(a, &recheck_cam)))
        .await?;
    let img = read_res?;
    let hash = sha256_hex_prefix(&img.bytes, 8);
    let etag = format!(
        "\"timed.{}.{}.{}.{}\"",
        camera_id.as_str(),
        img.at_us,
        img.width,
        hash
    );
    if if_none_match_weak(headers, &etag) {
        return build_timed_still_not_modified(&etag, SNAPSHOT_CACHE_CONTROL, img.at_us);
    }
    build_timed_still_response(img, &etag, SNAPSHOT_CACHE_CONTROL)
}

/// `GET /v0/cameras/{id}/stills/nearest?t=`
pub(crate) async fn timed_still_nearest(
    s: Arc<Shared>,
    proof: Proof,
    raw_camera: &str,
    query: &str,
    headers: &HeaderMap,
) -> Result<Response> {
    let parsed = Id::try_from(raw_camera.to_owned()).ok();
    let camera_for_auth = parsed.clone();
    let auth_proof = proof.clone();
    let every_s = s
        .read(move |c| {
            auth_proof.read_only(c, |a| match &camera_for_auth {
                Some(id) => a.camera_timed_stills_every_s(id).map(Some),
                None => Ok(None),
            })
        })
        .await?;
    let (Some(camera_id), Some(every_s)) = (parsed, every_s) else {
        return Err(Error::Rule("malformed"));
    };
    let q: TimedStillNearestQuery =
        serde_urlencoded::from_str(query).map_err(|_| Error::Rule("malformed"))?;
    let t_us = i64::from(q.t);
    let tolerance_us = if every_s > 0 {
        i64::from(every_s).saturating_mul(1_000_000)
    } else {
        FALLBACK_TIMED_STILLS_TOLERANCE_US
    };
    let routes = get_routes(&s)?;
    let timed_reader = routes.timed_reader.clone().ok_or(Error::Unavailable)?;
    if !(routes.images_ready)() {
        return Err(Error::Unavailable);
    }
    let camera_str = camera_id.as_str().to_owned();
    let read_res = s
        .run_picture_read(move || -> Result<StoredImage> {
            let reader = (timed_reader)().map_err(map_store_error)?;
            reader
                .timed_still_nearest(&camera_str, t_us, tolerance_us)
                .map_err(map_store_error)?
                .ok_or(Error::Rule("not_found"))
        })
        .await;
    // Recheck playback grant as the last awaited step before choosing 200, 304, or the read error.
    let recheck_cam = camera_id.clone();
    s.read(move |c| proof.read_only(c, |a| require_camera_playback(a, &recheck_cam)))
        .await?;
    let img = read_res?;
    let served_at_us = img.at_us;
    let hash = sha256_hex_prefix(&img.bytes, 8);
    let etag = format!(
        "\"timed.{}.{}.{}.{}\"",
        camera_id.as_str(),
        served_at_us,
        img.width,
        hash
    );
    let cache_control = if served_at_us == t_us {
        SNAPSHOT_CACHE_CONTROL
    } else {
        PICTURE_NEAREST_CACHE_CONTROL
    };
    if if_none_match_weak(headers, &etag) {
        return build_timed_still_not_modified(&etag, cache_control, served_at_us);
    }
    build_timed_still_response(img, &etag, cache_control)
}

#[cfg(test)]
mod tests {
    mod enhance;

    use super::*;
    use crate::{AnalysisRoutes, Peer, Server};
    use axum::{
        Extension,
        body::{Bytes, to_bytes},
        http::{Method, Request},
    };
    use hyper_util::{
        rt::{TokioIo, TokioTimer},
        service::TowerToHyperService,
    };
    use serde_json::{Value, json};
    use std::{
        net::{IpAddr, Ipv4Addr},
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::Mutex,
    };
    use sw_analysis_store::{
        AnalysisStore, Image, IncidentRow, NewRun, NewSnapshot, NewSubject, RunId, RunKind, WriteOp,
    };
    use sw_api::{IssueKey, MAX_EXACT, PutCamera, PutGrant, PutProfiles, PutUser, Role as ApiRole};
    use sw_control::{Condition, Credential, Receipt, ResourceKind};
    use tempfile::TempDir;
    use uuid::Uuid;

    const CAM_A: &str = "00000000-0000-4000-8000-00000000000a";
    const CAM_B: &str = "00000000-0000-4000-8000-00000000000b";
    const SEC: i64 = 1_000_000;

    fn id(raw: &str) -> Id {
        Id::try_from(raw.to_owned()).unwrap()
    }

    struct RawReply {
        status: u16,
        headers: HeaderMap,
        body: Bytes,
    }

    impl RawReply {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers.get(name).and_then(|v| v.to_str().ok())
        }

        fn json(&self) -> Value {
            serde_json::from_slice(&self.body).unwrap()
        }
    }

    struct Harness {
        _dir: TempDir,
        image_root: PathBuf,
        /// What the routes' `images_ready` answers (the probe's last look, in the server).
        images_ready: Arc<std::sync::atomic::AtomicBool>,
        server: Server,
        store: Arc<Mutex<AnalysisStore>>,
        timed_store: Arc<Mutex<sw_analysis_store::TimedStore>>,
        run_id: RunId,
    }

    impl Harness {
        async fn new(with_analysis: bool) -> Self {
            let dir = TempDir::new().unwrap();
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            let socket = dir.path().join("spywake.sock");
            let server = Server::bind(dir.path(), &socket, "127.0.0.1:0".parse().unwrap(), None)
                .await
                .unwrap();

            let db_path = dir.path().join("analysis.sqlite");
            let timed_db_path = dir.path().join("timed-stills.sqlite");
            let image_root = dir.path().join("analysis");
            let mut store = AnalysisStore::open(&db_path, &image_root).unwrap();
            let timed_store = Arc::new(Mutex::new(
                sw_analysis_store::TimedStore::open(&timed_db_path, &image_root).unwrap(),
            ));
            let run_id = store
                .live_run(NewRun {
                    kind: RunKind::Live,
                    model: "rf-detr-nano@1".to_owned(),
                    model_sha256: "test-hash".to_owned(),
                    compute: "ane".to_owned(),
                    label: None,
                    started_us: 0,
                })
                .unwrap()
                .id;
            let store = Arc::new(Mutex::new(store));
            let images_ready = Arc::new(std::sync::atomic::AtomicBool::new(true));
            if with_analysis {
                let reader_store = store.clone();
                let timed_reader_store = timed_store.clone();
                let ready = images_ready.clone();
                server.set_analysis(AnalysisRoutes {
                    images_ready: Arc::new(move || {
                        ready.load(std::sync::atomic::Ordering::Acquire)
                    }),
                    reader: Arc::new(move || reader_store.lock().unwrap().reader()),
                    timed_reader: Some(Arc::new(move || {
                        timed_reader_store.lock().unwrap().reader()
                    })),
                    timezone: "Etc/UTC".to_owned(),
                });
            }
            let admin_id = id(&Uuid::new_v4().hyphenated().to_string());
            server
                .shared()
                .database(move |c| {
                    c.authorized(Credential::Owner, "unix", |a| {
                        a.put_user(
                            &admin_id,
                            Condition::Create,
                            PutUser {
                                email: None,
                                name: "admin".into(),
                                role: ApiRole::Admin,
                                grants: vec![],
                                can_switch_mode: None,
                                may_send_links: None,
                            },
                        )?;
                        Ok(())
                    })
                })
                .await
                .unwrap();
            Self {
                _dir: dir,
                image_root,
                images_ready,
                server,
                store,
                timed_store,
                run_id,
            }
        }

        async fn add_camera(&self, camera_id: &str, name: &str) {
            let cam_id = id(camera_id);
            let name = name.to_owned();
            self.server
                .shared()
                .database(move |c| {
                    c.authorized(Credential::Owner, "unix", |a| {
                        let put = PutCamera {
                            text_overlays_follow_defaults: None,
                            text_overlays_viewing_version: None,
                            text_overlays: None,
                            name,
                            enabled: true,
                            state: None,
                            camera_events: None,
                            sound: None,
                            speaker: None,
                            template_id: None,
                            credential_id: None,
                            management: None,
                            endpoints: PutProfiles {
                                main: Some("rtsp://127.0.0.1:554/main".into()),
                                sub: Some("rtsp://127.0.0.1:554/sub".into()),
                            },
                            settings: PutProfiles {
                                main: vec![],
                                sub: vec![],
                            },
                        };
                        a.put_resource(
                            ResourceKind::Camera,
                            &cam_id,
                            Condition::Create,
                            serde_json::to_value(put)?,
                        )?;
                        Ok(())
                    })
                })
                .await
                .unwrap();
        }

        async fn issue_viewer_token(&self, grants: Vec<PutGrant>) -> String {
            self.issue_viewer(grants).await.0
        }

        /// Gives the viewer `user` (at `version`) `grants` instead of its own; its new version.
        async fn set_viewer_grants(&self, user: &Id, version: u64, grants: Vec<PutGrant>) -> u64 {
            let user = user.clone();
            self.server
                .shared()
                .database(move |c| {
                    c.authorized(Credential::Owner, "unix", |a| {
                        a.put_user(
                            &user,
                            Condition::Match(version),
                            PutUser {
                                email: None,
                                name: "viewer".into(),
                                role: ApiRole::Viewer,
                                grants,
                                can_switch_mode: None,
                                may_send_links: None,
                            },
                        )
                    })
                })
                .await
                .map(|item| u64::from(item.version))
                .unwrap()
        }

        /// A viewer with `grants`, and a key for it: the key's token, the viewer, and its version.
        async fn issue_viewer(&self, grants: Vec<PutGrant>) -> (String, Id, u64) {
            let user_id = id(&Uuid::new_v4().hyphenated().to_string());
            let receipt_key = id(&Uuid::new_v4().hyphenated().to_string());
            self.server
                .shared()
                .database(move |c| {
                    c.authorized(Credential::Owner, "unix", |a| {
                        let user = a.put_user(
                            &user_id,
                            Condition::Create,
                            PutUser {
                                email: None,
                                name: "viewer".into(),
                                role: ApiRole::Viewer,
                                grants: grants.clone(),
                                can_switch_mode: None,
                                may_send_links: None,
                            },
                        )?;
                        let receipt = Receipt {
                            key: &receipt_key,
                            method: "POST",
                            target: "/v0/keys",
                            content_type: "application/json",
                            body: b"{}",
                        };
                        let issued = a.key(
                            IssueKey {
                                user_id: user_id.clone(),
                                name: "viewer-key".into(),
                                grants,
                                expires_us: None,
                            },
                            receipt,
                        )?;
                        Ok((
                            issued.token.unwrap().expose().to_owned(),
                            user_id.clone(),
                            u64::from(user.version),
                        ))
                    })
                })
                .await
                .unwrap()
        }

        fn add_snapshot(
            &self,
            camera: &str,
            at_us: i64,
            media_type: &str,
            renditions: Vec<Image>,
        ) -> Uuid {
            self.add_snapshot_with_subject(camera, at_us, media_type, renditions, None)
        }

        fn add_snapshot_with_subject(
            &self,
            camera: &str,
            at_us: i64,
            media_type: &str,
            renditions: Vec<Image>,
            subject: Option<NewSubject>,
        ) -> Uuid {
            let incident_uuid = Uuid::new_v4();
            let snapshot_uuid = Uuid::new_v4();
            let mut store = self.store.lock().unwrap();
            store
                .apply(vec![WriteOp::Incident(IncidentRow {
                    uuid: incident_uuid,
                    run: self.run_id,
                    camera: camera.to_owned(),
                    kind: "object".to_owned(),
                    start_us: at_us,
                    end_us: Some(at_us + 5 * SEC),
                    activity_start_us: at_us,
                    activity_end_us: at_us + 4 * SEC,
                    snapshot: Some(snapshot_uuid),
                    motion_peak: None,
                    motion_grid: None,
                    detector_ran: None,
                    camera_kind: None,
                    topic: None,
                    end_reason: Some("ended".to_owned()),
                    tracks: vec![],
                    classes: vec![(1, 1)],
                    zones: vec![],
                    region: None,
                    with_person: None,
                })])
                .unwrap();
            store
                .append_snapshot(
                    NewSnapshot {
                        uuid: snapshot_uuid,
                        incident: incident_uuid,
                        camera: camera.to_owned(),
                        at_us,
                        media_type: media_type.to_owned(),
                        boxes_json: "[]".to_owned(),
                        subject,
                    },
                    renditions,
                )
                .unwrap();
            snapshot_uuid
        }

        fn add_preview(
            &self,
            camera: &str,
            at_us: i64,
            width: u16,
            media_type: &str,
            bytes: &[u8],
        ) {
            self.store
                .lock()
                .unwrap()
                .append_preview(
                    camera,
                    at_us,
                    Image {
                        width,
                        height: width / 2,
                        bytes: bytes.to_vec(),
                    },
                    media_type,
                )
                .unwrap();
        }

        async fn get_owner(&self, target: &str, extra_headers: &[(&str, &str)]) -> RawReply {
            self.request(Peer::Owner, None, target, extra_headers).await
        }

        async fn get_bearer(
            &self,
            token: &str,
            target: &str,
            extra_headers: &[(&str, &str)],
        ) -> RawReply {
            self.request(
                Peer::Tls(IpAddr::V4(Ipv4Addr::LOCALHOST)),
                Some(token),
                target,
                extra_headers,
            )
            .await
        }

        async fn post_bearer(
            &self,
            token: &str,
            target: &str,
            extra_headers: &[(&str, &str)],
            body: &[u8],
        ) -> RawReply {
            let peer = Peer::Tls(IpAddr::V4(Ipv4Addr::LOCALHOST));
            let body = Body::from(body.to_vec());
            self.send(Method::POST, peer, Some(token), target, extra_headers, body)
                .await
        }

        async fn request(
            &self,
            peer: Peer,
            bearer: Option<&str>,
            target: &str,
            extra_headers: &[(&str, &str)],
        ) -> RawReply {
            let get = Method::GET;
            self.send(get, peer, bearer, target, extra_headers, Body::empty())
                .await
        }

        async fn send(
            &self,
            method: Method,
            peer: Peer,
            bearer: Option<&str>,
            target: &str,
            extra_headers: &[(&str, &str)],
            body: Body,
        ) -> RawReply {
            let app = crate::http::routes()
                .with_state(self.server.shared())
                .layer(Extension(peer));
            let (client_io, server_io) = tokio::io::duplex(256 * 1024);
            let server_task = tokio::spawn(async move {
                let mut builder = hyper::server::conn::http1::Builder::new();
                builder.timer(TokioTimer::new());
                let _ = builder
                    .serve_connection(TokioIo::new(server_io), TowerToHyperService::new(app))
                    .await;
            });
            let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(client_io))
                .await
                .unwrap();
            let client_task = tokio::spawn(conn);
            let mut req = Request::builder()
                .method(method)
                .uri(target)
                .header(header::HOST, "localhost")
                .header(header::CONNECTION, "close");
            if let Some(token) = bearer {
                req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            for (name, value) in extra_headers {
                req = req.header(*name, *value);
            }
            let response = sender.send_request(req.body(body).unwrap()).await.unwrap();
            let status = response.status().as_u16();
            let headers = response.headers().clone();
            let body = to_bytes(Body::new(response.into_body()), 8 * 1024 * 1024)
                .await
                .unwrap();
            drop(sender);
            let _ = client_task.await;
            let _ = server_task.await;
            RawReply {
                status,
                headers,
                body,
            }
        }
    }

    /// Handed-off notifications to one native device: a (delivery path, ticket) for each picture, the device's bearer
    /// token, and its viewer with the version of its grants.
    struct Notified {
        sent: Vec<(String, String)>,
        bearer: String,
        user: Id,
        version: u64,
    }

    impl Harness {
        async fn notified(&self, pictures: Vec<sw_control::apple_push::Picture>) -> Notified {
            use sw_api::{AppleDevices, ApplePushEnvironment, Delivery, Redeem, RegisterApplePush};
            use sw_control::apple_push::{Event, Keys};
            let grants = vec![PutGrant {
                camera_id: id(CAM_A),
                live: true,
                playback: true,
                sound: false,
                talk: false,
            }];
            let (_, user, version) = self.issue_viewer(grants).await;
            let keys = Keys::open(self._dir.path()).unwrap();
            let account = user.clone();
            let (sent, bearer) = self
                .server
                .shared()
                .database(move |c| {
                    let key = id(&Uuid::new_v4().to_string());
                    let receipt = |target| Receipt {
                        key: &key,
                        method: "POST",
                        target,
                        content_type: "application/json",
                        body: b"{}",
                    };
                    let (code, _) = c.authorized(Credential::Owner, "unix", |a| {
                        a.pair(&account, receipt("/v0/pairings"))
                    })?;
                    let device = c
                        .redeem(
                            Redeem {
                                code,
                                name: "phone".into(),
                                delivery: Delivery::Bearer,
                            },
                            receipt("/v0/pairings/redeem"),
                            "fixture",
                        )?
                        .response;
                    let bearer = device.token.unwrap().expose().to_owned();
                    let token = Credential::Token {
                        value: &bearer,
                        cookie: false,
                    };
                    let registration = RegisterApplePush {
                        token: "0123456789abcdef".repeat(4).into(),
                        topic: "com.spywake.app".into(),
                        key_id: key.clone(),
                        // The X25519 base point, a synthetic public key.
                        public_key: "CQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into(),
                    };
                    c.authorized(token, "fixture", |a| {
                        a.register_apple(
                            &keys,
                            ApplePushEnvironment::Development,
                            registration,
                            true,
                        )
                    })?;
                    let recipients = AppleDevices {
                        account_ids: vec![account],
                        send_end: false,
                    };
                    let mut sent = Vec::new();
                    for picture in pictures {
                        let event = Event {
                            camera_id: CAM_A,
                            camera_name: "Front",
                            class: "person",
                            description: "person on Front",
                            incident_id: &Uuid::new_v4().to_string(),
                            start_us: SEC,
                            reached_us: None,
                            phase: "start",
                            picture: Some(picture),
                        };
                        c.queue_apple(&keys, "rule", &recipients, &event)?;
                        let due = c.next_apple(&keys, true)?.unwrap();
                        let ticket = keys.picture_ticket(&due.id.to_string(), &due.generation)?;
                        c.finish_apple(&due, sw_control::apple_push::Outcome::Accepted)?;
                        sent.push((format!("/v0/apple-push/pictures/{}", due.id), ticket));
                    }
                    Ok((sent, bearer))
                })
                .await
                .unwrap();
            Notified {
                sent,
                bearer,
                user,
                version,
            }
        }

        /// A request from `source` with `authorization`, and no device session.
        async fn get_from(&self, source: u8, authorization: &str, target: &str) -> RawReply {
            let peer = Peer::Tls(IpAddr::V4(Ipv4Addr::new(192, 0, 2, source)));
            self.request(peer, None, target, &[("Authorization", authorization)])
                .await
        }
    }

    fn full(snapshot: Uuid) -> sw_control::apple_push::Picture {
        sw_control::apple_push::Picture {
            snapshot,
            subject: false,
        }
    }

    fn still(width: u16, bytes: &[u8]) -> Image {
        Image {
            width,
            height: width / 2,
            bytes: bytes.to_vec(),
        }
    }

    #[tokio::test]
    async fn a_ticket_fetches_its_own_notification_picture_and_opens_nothing_else() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let whole = h.add_snapshot(
            CAM_A,
            SEC,
            "image/webp",
            vec![still(640, b"wide"), still(320, b"narrow")],
        );
        let cropped = h.add_snapshot_with_subject(
            CAM_A,
            2 * SEC,
            "image/jpeg",
            vec![still(320, b"behind")],
            Some(NewSubject {
                region: sw_geom::Rect::new(0.1, 0.1, 0.5, 0.5).unwrap(),
                image: still(200, b"crop"),
            }),
        );
        let limit = h.add_snapshot(CAM_A, 3 * SEC, "image/png", vec![still(320, &[7; 1 << 20])]);
        let above = h.add_snapshot(
            CAM_A,
            4 * SEC,
            "image/webp",
            vec![still(320, &[7; (1 << 20) + 1])],
        );
        let n = h
            .notified(vec![
                full(whole),
                sw_control::apple_push::Picture {
                    snapshot: cropped,
                    subject: true,
                },
                full(limit),
                full(above),
                full(Uuid::new_v4()),
                full(cropped),
            ])
            .await;
        let authorization = |n: &Notified, i: usize| format!("Spywake-Picture {}", n.sent[i].1);

        // The whole picture says which part of it is meant, for the thumbnail: here by its crop, as no boxes are stored with
        // it. The crop itself has nothing to say.
        for (i, region) in [
            (0, None),
            (1, None),
            (5, Some("0.1833, 0.1833, 0.3333, 0.3333")),
        ] {
            let reply = h.get_from(1, &authorization(&n, i), &n.sent[i].0).await;
            assert_eq!(reply.status, 200, "{i}");
            assert_eq!(reply.header("x-subject-region"), region, "{i}");
        }

        // The event's still at 640 wide, else the widest stored, or its crop.
        for (i, media_type, bytes) in [
            (0, "image/webp", b"wide".to_vec()),
            (1, "image/jpeg", b"crop".to_vec()),
            (2, "image/png", vec![7; 1 << 20]),
            (0, "image/webp", b"wide".to_vec()),
        ] {
            let reply = h.get_from(1, &authorization(&n, i), &n.sent[i].0).await;
            assert_eq!(reply.status, 200, "{i}");
            assert_eq!(reply.header("content-type"), Some(media_type));
            assert_eq!(
                reply.header("content-length"),
                Some(bytes.len().to_string().as_str())
            );
            assert_eq!(reply.header("cache-control"), Some("no-store"));
            assert_eq!(reply.body, bytes);
        }

        // Every refusal is the same.
        let first = &n.sent[0].0;
        let device = format!("Bearer {}", n.bearer);
        let mut refusals = Vec::new();
        for (what, authorization, target) in [
            ("over 1 MiB", authorization(&n, 3), n.sent[3].0.as_str()),
            ("not stored", authorization(&n, 4), &n.sent[4].0),
            ("another delivery's", authorization(&n, 1), first),
            ("a device's bearer", device.clone(), first),
            ("as a bearer", format!("Bearer {}", n.sent[0].1), first),
            (
                "unknown delivery",
                authorization(&n, 0),
                "/v0/apple-push/pictures/00000000-0000-4000-8000-0000000000ff",
            ),
            (
                "no delivery ID",
                authorization(&n, 0),
                "/v0/apple-push/pictures/x",
            ),
        ] {
            let reply = h.get_from(2, &authorization, target).await;
            assert_eq!(reply.status, 404, "{what}");
            refusals.push((
                what,
                reply.json(),
                reply.headers.get("x-error-code").cloned(),
            ));
        }
        h.images_ready
            .store(false, std::sync::atomic::Ordering::Release);
        let away = h.get_from(2, &authorization(&n, 0), first).await;
        assert_eq!(away.status, 404);
        for (what, body, code) in refusals {
            assert_eq!(
                (body, code),
                (away.json(), away.headers.get("x-error-code").cloned()),
                "{what}"
            );
        }

        // The ticket is no credential anywhere else.
        let tap = first.replace("pictures", "taps");
        let snapshot = format!("/v0/snapshots/{whole}");
        assert_eq!(h.get_from(3, &device, &tap).await.status, 200);
        for target in ["/v0/info", "/v0/snapshot", snapshot.as_str(), tap.as_str()] {
            let reply = h.get_from(3, &authorization(&n, 0), target).await;
            assert_eq!(reply.status, 401, "{target}");
        }
    }

    #[test]
    fn a_thumbnail_is_about_the_boxes_active_at_that_moment() {
        let stored = |x, y, active| {
            format!(
                r#"{{"track_id":"t","class":1,"x":{x},"y":{y},"width":13107,"height":6553,"active":{active}}}"#
            )
        };
        let list = |items: &[String]| format!("[{}]", items.join(","));
        let rounded = |boxes: &str| around(boxes).map(|r| r.map(|v| (v * 100.0).round() / 100.0));
        let (car, person) = (stored(0, 32768, false), stored(39321, 6553, true));
        assert_eq!(
            rounded(&list(&[car.clone(), person.clone()])),
            Some([0.6, 0.1, 0.2, 0.1])
        );
        assert_eq!(
            rounded(&list(&[car, person]).replace("true", "false")),
            Some([0.0, 0.1, 0.8, 0.5])
        );
        assert_eq!((around("[]"), around("?")), (None, None));
    }

    /// Guesses never reach the picture store, and are limited with every other refused credential.
    #[tokio::test]
    async fn wrong_tickets_read_no_picture_and_are_limited() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let snap = h.add_snapshot(CAM_A, SEC, "image/webp", vec![still(320, b"narrow")]);
        let n = h.notified(vec![full(snap)]).await;
        let opened = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (counted, store) = (opened.clone(), h.store.clone());
        h.server.set_analysis(AnalysisRoutes {
            images_ready: Arc::new(|| true),
            reader: Arc::new(move || {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                store.lock().unwrap().reader()
            }),
            timed_reader: None,
            timezone: "Etc/UTC".to_owned(),
        });
        let (path, ticket) = &n.sent[0];
        for _ in 0..10 {
            let reply = h
                .get_from(1, "Spywake-Picture AAAAAAAAAAAAAAAAAAAAAA", path)
                .await;
            assert_eq!(reply.status, 404);
        }
        let right = format!("Spywake-Picture {ticket}");
        let limited = h.get_from(1, &right, path).await;
        assert_eq!(limited.status, 429);
        assert_eq!(limited.header("x-error-code"), Some("rate_limited"));
        let bearer = format!("Bearer {}", n.bearer);
        assert_eq!(h.get_from(1, &bearer, "/v0/info").await.status, 429);
        assert_eq!(opened.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(h.get_from(2, &right, path).await.status, 200);
        assert_eq!(opened.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// A grant removed while the picture is read refuses it, as on the other picture routes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn playback_withdrawn_during_a_notification_picture_read_answers_404() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let snap = h.add_snapshot(CAM_A, SEC, "image/webp", vec![still(320, b"narrow")]);
        let n = h.notified(vec![full(snap)]).await;
        let (entered, reading) = std::sync::mpsc::channel::<()>();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let (released, store) = (Mutex::new(released), h.store.clone());
        h.server.set_analysis(AnalysisRoutes {
            images_ready: Arc::new(|| true),
            reader: Arc::new(move || {
                let _ = entered.send(());
                let _ = released
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5));
                store.lock().unwrap().reader()
            }),
            timed_reader: None,
            timezone: "Etc/UTC".to_owned(),
        });
        let withdraw = async {
            tokio::task::spawn_blocking(move || {
                reading
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
            })
            .await
            .unwrap();
            h.set_viewer_grants(&n.user, n.version, vec![]).await;
            release.send(()).unwrap();
        };
        let authorization = format!("Spywake-Picture {}", n.sent[0].1);
        let (reply, ()) = tokio::join!(h.get_from(1, &authorization, &n.sent[0].0), withdraw);
        assert_eq!(reply.status, 404);
    }

    #[tokio::test]
    async fn snapshot_width_choice() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let bytes_320 = b"small-320-rendition";
        let bytes_640 = b"larger-640-rendition-bytes";
        let snap = h.add_snapshot(
            CAM_A,
            10 * SEC,
            "image/webp",
            vec![
                Image {
                    width: 640,
                    height: 360,
                    bytes: bytes_640.to_vec(),
                },
                Image {
                    width: 320,
                    height: 180,
                    bytes: bytes_320.to_vec(),
                },
            ],
        );
        let snap_str = snap.hyphenated().to_string();

        let r200 = h
            .get_owner(&format!("/v0/snapshots/{snap_str}?width=200"), &[])
            .await;
        assert_eq!(r200.status, 200);
        assert_eq!(r200.body.as_ref(), bytes_320);
        assert_eq!(r200.header("content-type"), Some("image/webp"));
        assert_eq!(
            r200.header("content-length"),
            Some(bytes_320.len().to_string().as_str())
        );
        assert_eq!(
            r200.header("etag"),
            Some(format!("\"{snap_str}.320\"").as_str())
        );

        let r500 = h
            .get_owner(&format!("/v0/snapshots/{snap_str}?width=500"), &[])
            .await;
        assert_eq!(r500.status, 200);
        assert_eq!(r500.body.as_ref(), bytes_640);
        assert_eq!(r500.header("content-type"), Some("image/webp"));
        assert_eq!(
            r500.header("content-length"),
            Some(bytes_640.len().to_string().as_str())
        );
        assert_eq!(
            r500.header("etag"),
            Some(format!("\"{snap_str}.640\"").as_str())
        );

        let r_none = h.get_owner(&format!("/v0/snapshots/{snap_str}"), &[]).await;
        assert_eq!(r_none.status, 200);
        assert_eq!(r_none.body.as_ref(), bytes_640);
        assert_eq!(r_none.header("content-type"), Some("image/webp"));
        assert_eq!(
            r_none.header("content-length"),
            Some(bytes_640.len().to_string().as_str())
        );
        assert_eq!(
            r_none.header("etag"),
            Some(format!("\"{snap_str}.640.{}\"", sha256_hex_prefix(bytes_640, 8)).as_str())
        );

        // Width above the stored maximum (including above u16::MAX) returns the largest stored rendition,
        // and the stored media type is preserved verbatim.
        let r_huge = h
            .get_owner(&format!("/v0/snapshots/{snap_str}?width=100000"), &[])
            .await;
        assert_eq!(r_huge.status, 200);
        assert_eq!(r_huge.body.as_ref(), bytes_640);

        let custom = h.add_snapshot(
            CAM_A,
            20 * SEC,
            "image/jpeg",
            vec![Image {
                width: 640,
                height: 360,
                bytes: b"jpeg-bytes".to_vec(),
            }],
        );
        let r_custom = h
            .get_owner(&format!("/v0/snapshots/{}", custom.hyphenated()), &[])
            .await;
        assert_eq!(r_custom.status, 200);
        assert_eq!(r_custom.header("content-type"), Some("image/jpeg"));
    }

    #[tokio::test]
    async fn snapshot_cache_headers() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let bytes = b"snapshot-payload";
        let snap = h.add_snapshot(
            CAM_A,
            10 * SEC,
            "image/webp",
            vec![Image {
                width: 640,
                height: 360,
                bytes: bytes.to_vec(),
            }],
        );
        let snap_str = snap.hyphenated().to_string();
        let expected_etag = format!("\"{snap_str}.640\"");
        let expected_revalidated_etag =
            format!("\"{snap_str}.640.{}\"", sha256_hex_prefix(bytes, 8));
        // Without a width the answer could become a rendition later: revalidated with a byte-derived ETag.
        // An explicit width covered by the original can never change.
        let largest = h.get_owner(&format!("/v0/snapshots/{snap_str}"), &[]).await;
        assert_eq!(largest.header("cache-control"), Some("private, no-cache"));
        assert_eq!(
            largest.header("etag"),
            Some(expected_revalidated_etag.as_str())
        );
        let path = format!("/v0/snapshots/{snap_str}?width=640");

        let first = h.get_owner(&path, &[]).await;
        assert_eq!(first.status, 200);
        assert_eq!(
            first.header("cache-control"),
            Some("private, max-age=31536000, immutable")
        );
        assert_eq!(first.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(first.header("etag"), Some(expected_etag.as_str()));
        assert_eq!(
            first.header("content-length"),
            Some(bytes.len().to_string().as_str())
        );
        assert_eq!(first.body.as_ref(), bytes);

        let cached = h
            .get_owner(&path, &[("If-None-Match", &expected_etag)])
            .await;
        assert_eq!(cached.status, 304);
        assert!(cached.body.is_empty());
        assert_eq!(cached.header("etag"), Some(expected_etag.as_str()));
        assert_eq!(cached.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(
            cached.header("cache-control"),
            Some("private, max-age=31536000, immutable")
        );

        // Weak tag matches under RFC 9110 §13.1.2 weak comparison (both W/ and w/).
        for prefix in ["W/", "w/"] {
            let weak = format!("{prefix}{expected_etag}");
            let weak_reply = h.get_owner(&path, &[("If-None-Match", &weak)]).await;
            assert_eq!(weak_reply.status, 304, "{weak}");
            assert!(weak_reply.body.is_empty());
            assert_eq!(weak_reply.header("etag"), Some(expected_etag.as_str()));
            assert_eq!(
                weak_reply.header("cache-control"),
                Some("private, max-age=31536000, immutable")
            );
        }

        // Wildcard matches any representation.
        let star = h.get_owner(&path, &[("If-None-Match", "*")]).await;
        assert_eq!(star.status, 304);
        assert!(star.body.is_empty());
        assert_eq!(star.header("etag"), Some(expected_etag.as_str()));
        assert_eq!(
            star.header("cache-control"),
            Some("private, max-age=31536000, immutable")
        );

        // List with multiple tags matches when one strong tag matches.
        let list_header = format!("\"other\", {expected_etag}");
        let list_reply = h.get_owner(&path, &[("If-None-Match", &list_header)]).await;
        assert_eq!(list_reply.status, 304);
        assert!(list_reply.body.is_empty());

        // Non-matching strong tag returns 200.
        let miss = h
            .get_owner(&path, &[("If-None-Match", &format!("\"{snap_str}.320\""))])
            .await;
        assert_eq!(miss.status, 200);
        assert_eq!(miss.body.as_ref(), bytes);
    }

    #[tokio::test]
    async fn snapshot_subject_crop() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        h.add_camera(CAM_B, "Back").await;
        let crop_bytes = b"subject-crop-256";
        let renditions = || {
            vec![
                Image {
                    width: 640,
                    height: 360,
                    bytes: b"whole-640".to_vec(),
                },
                Image {
                    width: 320,
                    height: 180,
                    bytes: b"whole-320".to_vec(),
                },
            ]
        };
        let snap = h.add_snapshot_with_subject(
            CAM_A,
            10 * SEC,
            "image/webp",
            renditions(),
            Some(NewSubject {
                region: sw_geom::Rect {
                    x: 0.3,
                    y: 0.3,
                    w: 0.4,
                    h: 0.4,
                },
                image: Image {
                    width: 256,
                    height: 144,
                    bytes: crop_bytes.to_vec(),
                },
            }),
        );
        let snap_str = snap.hyphenated().to_string();
        let etag = format!("\"{snap_str}.subject.256\"");

        // Any width gets the one stored crop, with its own ETag and the immutable caching.
        for query in [
            "crop=subject",
            "crop=subject&width=96",
            "width=1000&crop=subject",
        ] {
            let r = h
                .get_owner(&format!("/v0/snapshots/{snap_str}?{query}"), &[])
                .await;
            assert_eq!(r.status, 200, "{query}");
            assert_eq!(r.body.as_ref(), crop_bytes);
            assert_eq!(r.header("content-type"), Some("image/webp"));
            assert_eq!(r.header("etag"), Some(etag.as_str()));
            assert_eq!(
                r.header("cache-control"),
                Some("private, max-age=31536000, immutable")
            );
            assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
        }
        let path = format!("/v0/snapshots/{snap_str}?crop=subject");
        let cached = h.get_owner(&path, &[("If-None-Match", &etag)]).await;
        assert_eq!(cached.status, 304);
        assert!(cached.body.is_empty());
        assert_eq!(cached.header("etag"), Some(etag.as_str()));
        assert_eq!(
            cached.header("cache-control"),
            Some("private, max-age=31536000, immutable")
        );
        // The crop's ETag never matches the whole picture's, nor the other way round.
        let whole = h
            .get_owner(
                &format!("/v0/snapshots/{snap_str}?width=200"),
                &[("If-None-Match", &etag)],
            )
            .await;
        assert_eq!(whole.status, 200);
        assert_eq!(whole.body.as_ref(), b"whole-320");
        let miss = h
            .get_owner(&path, &[("If-None-Match", &format!("\"{snap_str}.256\""))])
            .await;
        assert_eq!(miss.status, 200);

        // A snapshot without a crop, or an unknown one: 404. Another crop value: 400. Width 0: 422.
        let plain = h.add_snapshot(CAM_A, 20 * SEC, "image/webp", renditions());
        let r = h
            .get_owner(
                &format!("/v0/snapshots/{}?crop=subject", plain.hyphenated()),
                &[],
            )
            .await;
        assert_eq!(r.status, 404);
        assert_eq!(r.json()["code"], "not_found");
        let r = h
            .get_owner(
                &format!("/v0/snapshots/{}?crop=subject", Uuid::new_v4().hyphenated()),
                &[],
            )
            .await;
        assert_eq!(r.status, 404);
        let r = h
            .get_owner(&format!("/v0/snapshots/{snap_str}?crop=face"), &[])
            .await;
        assert_eq!(r.status, 400);
        assert_eq!(r.json()["code"], "malformed");
        let r = h
            .get_owner(
                &format!("/v0/snapshots/{snap_str}?crop=subject&width=0"),
                &[],
            )
            .await;
        assert_eq!(r.status, 422);

        // The crop needs the playback grant on its camera, as the snapshot does.
        let other_viewer = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_B),
                live: true,
                playback: true,
                sound: false,
                talk: false,
            }])
            .await;
        let r = h.get_bearer(&other_viewer, &path, &[]).await;
        assert_eq!(r.status, 404);
        let viewer = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_A),
                live: false,
                playback: true,
                sound: false,
                talk: false,
            }])
            .await;
        let r = h.get_bearer(&viewer, &path, &[]).await;
        assert_eq!(r.status, 200);
        assert_eq!(r.body.as_ref(), crop_bytes);
    }

    #[tokio::test]
    async fn snapshot_needs_playback_grant() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        h.add_camera(CAM_B, "Back").await;
        let snap = h.add_snapshot(
            CAM_A,
            10 * SEC,
            "image/webp",
            vec![Image {
                width: 640,
                height: 360,
                bytes: b"cam-a-snap".to_vec(),
            }],
        );
        let path = format!("/v0/snapshots/{}", snap.hyphenated());

        // Viewer with playback only on CAM_B (none on CAM_A) gets 404.
        let other_viewer = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_B),
                live: true,
                playback: true,
                sound: false,
                talk: false,
            }])
            .await;
        let r = h.get_bearer(&other_viewer, &path, &[]).await;
        assert_eq!(r.status, 404);
        assert_eq!(r.json()["code"], "not_found");

        // Viewer with live-only grant on CAM_A gets 404 even with bad query or If-None-Match: *.
        let live_only = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_A),
                live: true,
                playback: false,
                sound: false,
                talk: false,
            }])
            .await;
        for (target, hdrs) in [
            (path.clone(), vec![]),
            (format!("{path}?width=0"), vec![]),
            (format!("{path}?width=notanumber"), vec![]),
            (path.clone(), vec![("If-None-Match", "*")]),
        ] {
            let r = h.get_bearer(&live_only, &target, &hdrs).await;
            assert_eq!(r.status, 404, "{target}");
            assert_eq!(r.json()["code"], "not_found");
        }

        // Viewer with playback grant on CAM_A succeeds.
        let playback_viewer = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_A),
                live: false,
                playback: true,
                sound: false,
                talk: false,
            }])
            .await;
        let ok = h.get_bearer(&playback_viewer, &path, &[]).await;
        assert_eq!(ok.status, 200);
        assert_eq!(ok.body.as_ref(), b"cam-a-snap");
    }

    #[tokio::test]
    async fn picture_nearest_within_tolerance() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        h.add_preview(CAM_A, 10 * SEC, 320, "image/webp", b"pic-at-10s");

        // With only the 10 s picture stored, 25,000,001 is 1 µs past the default 15 s tolerance -> 404.
        let past_default_10s = h
            .get_owner(&format!("/v0/cameras/{CAM_A}/picture?at_us=25000001"), &[])
            .await;
        assert_eq!(past_default_10s.status, 404);
        assert_eq!(past_default_10s.json()["code"], "not_found");

        h.add_preview(CAM_A, 20 * SEC, 320, "image/webp", b"pic-at-20s");

        // With both 10 s and 20 s pictures stored, 35,000,000 is exactly 15 s away (200) and
        // 35,000,001 is 1 µs past the default 15 s tolerance (404).
        let at_default_edge = h
            .get_owner(&format!("/v0/cameras/{CAM_A}/picture?at_us=35000000"), &[])
            .await;
        assert_eq!(at_default_edge.status, 200);
        assert_eq!(at_default_edge.body.as_ref(), b"pic-at-20s");
        assert_eq!(at_default_edge.header("x-picture-us"), Some("20000000"));

        let past_default_20s = h
            .get_owner(&format!("/v0/cameras/{CAM_A}/picture?at_us=35000001"), &[])
            .await;
        assert_eq!(past_default_20s.status, 404);
        assert_eq!(past_default_20s.json()["code"], "not_found");

        // 16 s is nearer 20 s (4 s) than 10 s (6 s), within default 15 s tolerance.
        // Because served time (20 s) != requested at_us (16 s), Cache-Control is private, no-cache.
        let r = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/picture?at_us={}", 16 * SEC),
                &[],
            )
            .await;
        assert_eq!(r.status, 200);
        assert_eq!(r.body.as_ref(), b"pic-at-20s");
        assert_eq!(r.header("x-picture-us"), Some("20000000"));
        assert_eq!(r.header("content-type"), Some("image/webp"));
        assert_eq!(r.header("content-length"), Some("10"));
        assert_eq!(r.header("cache-control"), Some("private, no-cache"));
        let expected_hash_20s = sha256_hex_prefix(b"pic-at-20s", 8);
        let expected_etag = format!("\"{CAM_A}.20000000.320.{expected_hash_20s}\"");
        assert_eq!(r.header("etag"), Some(expected_etag.as_str()));

        // Exact hit (at_us == 20 s) gets week-long Cache-Control on both 200 and 304.
        let exact = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/picture?at_us={}", 20 * SEC),
                &[],
            )
            .await;
        assert_eq!(exact.status, 200);
        assert_eq!(exact.body.as_ref(), b"pic-at-20s");
        assert_eq!(exact.header("x-picture-us"), Some("20000000"));
        assert_eq!(
            exact.header("cache-control"),
            Some("private, max-age=604800")
        );
        assert_eq!(exact.header("etag"), Some(expected_etag.as_str()));

        let exact_cached = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/picture?at_us={}", 20 * SEC),
                &[("If-None-Match", &expected_etag)],
            )
            .await;
        assert_eq!(exact_cached.status, 304);
        assert!(exact_cached.body.is_empty());
        assert_eq!(
            exact_cached.header("cache-control"),
            Some("private, max-age=604800")
        );
        assert_eq!(exact_cached.header("etag"), Some(expected_etag.as_str()));
        assert_eq!(exact_cached.header("x-picture-us"), Some("20000000"));

        // 25 s with tolerance 4 s has nothing in [21 s, 29 s] -> 404 not_found.
        let miss = h
            .get_owner(
                &format!(
                    "/v0/cameras/{CAM_A}/picture?at_us={}&tolerance_us={}",
                    25 * SEC,
                    4 * SEC
                ),
                &[],
            )
            .await;
        assert_eq!(miss.status, 404);
        assert_eq!(miss.json()["code"], "not_found");

        // Equidistant 15 s breaks ties to the earlier picture (10 s).
        let tie = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/picture?at_us={}", 15 * SEC),
                &[],
            )
            .await;
        assert_eq!(tie.status, 200);
        assert_eq!(tie.body.as_ref(), b"pic-at-10s");
        assert_eq!(tie.header("x-picture-us"), Some("10000000"));
        let expected_hash_10s = sha256_hex_prefix(b"pic-at-10s", 8);
        assert_eq!(
            tie.header("etag"),
            Some(format!("\"{CAM_A}.10000000.320.{expected_hash_10s}\"").as_str())
        );

        // width above stored width returns stored picture.
        let wide = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/picture?at_us={}&width=1920", 16 * SEC),
                &[],
            )
            .await;
        assert_eq!(wide.status, 200);
        assert_eq!(wide.body.as_ref(), b"pic-at-20s");

        // If-None-Match answers 304 for both strong and weak tags with ETag, Cache-Control,
        // X-Picture-Us and no body.
        let cached = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/picture?at_us={}", 16 * SEC),
                &[("If-None-Match", &expected_etag)],
            )
            .await;
        assert_eq!(cached.status, 304);
        assert!(cached.body.is_empty());
        assert_eq!(cached.header("etag"), Some(expected_etag.as_str()));
        assert_eq!(cached.header("cache-control"), Some("private, no-cache"));
        assert_eq!(cached.header("x-picture-us"), Some("20000000"));

        let weak_reply = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/picture?at_us={}", 16 * SEC),
                &[("If-None-Match", &format!("W/{expected_etag}"))],
            )
            .await;
        assert_eq!(weak_reply.status, 304);
        assert!(weak_reply.body.is_empty());
        assert_eq!(weak_reply.header("etag"), Some(expected_etag.as_str()));
        assert_eq!(
            weak_reply.header("cache-control"),
            Some("private, no-cache")
        );
        assert_eq!(weak_reply.header("x-picture-us"), Some("20000000"));
    }

    #[tokio::test]
    async fn picture_etag_changes_on_rewrite() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        h.add_preview(CAM_A, 20 * SEC, 320, "image/webp", b"first-preview-bytes");

        let path = format!("/v0/cameras/{CAM_A}/picture?at_us={}", 20 * SEC);
        let first = h.get_owner(&path, &[]).await;
        assert_eq!(first.status, 200);
        let old_etag = first.header("etag").unwrap().to_owned();
        let expected_old = format!(
            "\"{CAM_A}.20000000.320.{}\"",
            sha256_hex_prefix(b"first-preview-bytes", 8)
        );
        assert_eq!(old_etag, expected_old);

        // Rewrite the preview at the same (camera, at_us) and width with different bytes.
        h.add_preview(CAM_A, 20 * SEC, 320, "image/webp", b"rebuilt-preview-bytes");

        let revalidated = h.get_owner(&path, &[("If-None-Match", &old_etag)]).await;
        assert_eq!(revalidated.status, 200);
        assert_eq!(revalidated.body.as_ref(), b"rebuilt-preview-bytes");
        let new_etag = revalidated.header("etag").unwrap().to_owned();
        assert_ne!(new_etag, old_etag);
        assert_eq!(
            new_etag,
            format!(
                "\"{CAM_A}.20000000.320.{}\"",
                sha256_hex_prefix(b"rebuilt-preview-bytes", 8)
            )
        );

        let fresh = h.get_owner(&path, &[("If-None-Match", &new_etag)]).await;
        assert_eq!(fresh.status, 304);
        assert!(fresh.body.is_empty());
    }

    #[tokio::test]
    async fn picture_tolerance_cap() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        h.add_preview(CAM_A, 10 * SEC, 320, "image/webp", b"pic");

        let over = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/picture?at_us=0&tolerance_us=400000000"),
                &[],
            )
            .await;
        assert_eq!(over.status, 422);
        assert_eq!(over.json()["code"], "invalid_value");

        let just_over = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/picture?at_us=0&tolerance_us=300000001"),
                &[],
            )
            .await;
        assert_eq!(just_over.status, 422);
        assert_eq!(just_over.json()["code"], "invalid_value");

        let at_cap = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/picture?at_us=0&tolerance_us=300000000"),
                &[],
            )
            .await;
        assert_eq!(at_cap.status, 200);
        assert_eq!(at_cap.header("x-picture-us"), Some("10000000"));

        let zero_exact = h
            .get_owner(
                &format!(
                    "/v0/cameras/{CAM_A}/picture?at_us={}&tolerance_us=0",
                    10 * SEC
                ),
                &[],
            )
            .await;
        assert_eq!(zero_exact.status, 200);

        let zero_miss = h
            .get_owner(
                &format!(
                    "/v0/cameras/{CAM_A}/picture?at_us={}&tolerance_us=0",
                    10 * SEC + 1
                ),
                &[],
            )
            .await;
        assert_eq!(zero_miss.status, 404);
    }

    #[tokio::test]
    async fn pictures_list() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        for n in 1..=30_i64 {
            h.add_preview(CAM_A, n * SEC, 320, "image/webp", b"p");
        }

        let path = format!(
            "/v0/cameras/{CAM_A}/pictures?start_us={}&end_us={}&limit=10",
            SEC,
            30 * SEC
        );
        let r = h.get_owner(&path, &[]).await;
        assert_eq!(r.status, 200);
        assert_eq!(r.header("content-type"), Some("application/json"));
        assert_eq!(
            r.header("content-length"),
            Some(r.body.len().to_string().as_str())
        );
        assert_eq!(r.header("cache-control"), Some("private, no-cache"));

        let expected: Vec<i64> = (1..=10).map(|n| n * SEC).collect();
        assert_eq!(r.json(), json!({"times_us": expected}));

        // A picture at exactly end_us is included, while a later picture is excluded.
        h.add_preview(CAM_A, 31 * SEC, 320, "image/webp", b"p");
        let end_inclusive = h
            .get_owner(
                &format!(
                    "/v0/cameras/{CAM_A}/pictures?start_us={}&end_us={}&limit=10",
                    28 * SEC,
                    30 * SEC
                ),
                &[],
            )
            .await;
        assert_eq!(end_inclusive.status, 200);
        assert_eq!(
            end_inclusive.json(),
            json!({"times_us": [28 * SEC, 29 * SEC, 30 * SEC]})
        );

        let digest = Sha256::digest(&r.body);
        let expected_hex: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
        let expected_etag = format!("\"{expected_hex}\"");
        assert_eq!(r.header("etag"), Some(expected_etag.as_str()));

        // If-None-Match answers 304 for both strong and weak tags.
        let cached = h
            .get_owner(&path, &[("If-None-Match", &expected_etag)])
            .await;
        assert_eq!(cached.status, 304);
        assert!(cached.body.is_empty());
        assert_eq!(cached.header("etag"), Some(expected_etag.as_str()));
        assert_eq!(cached.header("cache-control"), Some("private, no-cache"));

        let weak = h
            .get_owner(&path, &[("If-None-Match", &format!("W/{expected_etag}"))])
            .await;
        assert_eq!(weak.status, 304);
        assert!(weak.body.is_empty());
        assert_eq!(weak.header("etag"), Some(expected_etag.as_str()));
        assert_eq!(weak.header("cache-control"), Some("private, no-cache"));
    }

    #[tokio::test]
    async fn pictures_default_limit_and_bounds() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        for n in 1..=505_i64 {
            h.add_preview(CAM_A, n * SEC, 320, "image/webp", b"p");
        }

        // Default limit is 500 (returns more than 100 when more are stored, capped at 500).
        let default_reply = h
            .get_owner(
                &format!(
                    "/v0/cameras/{CAM_A}/pictures?start_us={}&end_us={}",
                    SEC,
                    600 * SEC
                ),
                &[],
            )
            .await;
        assert_eq!(default_reply.status, 200);
        let parsed: Pictures = serde_json::from_slice(&default_reply.body).unwrap();
        assert_eq!(parsed.times_us.len(), 500);
        assert_eq!(i64::from(parsed.times_us[0]), SEC);
        assert_eq!(i64::from(parsed.times_us[499]), 500 * SEC);

        // Explicit limit=120 returns 120.
        let explicit_reply = h
            .get_owner(
                &format!(
                    "/v0/cameras/{CAM_A}/pictures?start_us={}&end_us={}&limit=120",
                    SEC,
                    600 * SEC
                ),
                &[],
            )
            .await;
        assert_eq!(explicit_reply.status, 200);
        let parsed: Pictures = serde_json::from_slice(&explicit_reply.body).unwrap();
        assert_eq!(parsed.times_us.len(), 120);

        // Out-of-bounds limits and invalid ranges give 422.
        for target in [
            format!("/v0/cameras/{CAM_A}/pictures?start_us=10&end_us=20&limit=0"),
            format!("/v0/cameras/{CAM_A}/pictures?start_us=10&end_us=20&limit=501"),
            format!("/v0/cameras/{CAM_A}/pictures?start_us=20&end_us=20"),
            format!("/v0/cameras/{CAM_A}/pictures?start_us=30&end_us=20"),
        ] {
            let r = h.get_owner(&target, &[]).await;
            assert_eq!(r.status, 422, "{target}");
            assert_eq!(r.json()["code"], "invalid_value", "{target}");
        }
    }

    #[tokio::test]
    async fn picture_and_pictures_need_playback_grant() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        h.add_camera(CAM_B, "Back").await;
        h.add_preview(CAM_A, 10 * SEC, 320, "image/webp", b"pic-a");

        // Unauthenticated gets 401 regardless of bad query or camera.
        for target in [
            format!("/v0/cameras/{CAM_A}/picture?at_us=bad"),
            format!("/v0/cameras/{CAM_A}/pictures?start_us=bad"),
            "/v0/snapshots/not-a-uuid?width=bad".to_owned(),
        ] {
            let r = h
                .request(
                    Peer::Tls(IpAddr::V4(Ipv4Addr::LOCALHOST)),
                    None,
                    &target,
                    &[],
                )
                .await;
            assert_eq!(r.status, 401, "{target}");
        }

        let live_only = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_A),
                live: true,
                playback: false,
                sound: false,
                talk: false,
            }])
            .await;
        // Hidden or live-only camera answers 404 BEFORE checking query parameters.
        for target in [
            format!("/v0/cameras/{CAM_A}/picture?at_us={}", 10 * SEC),
            format!("/v0/cameras/{CAM_A}/picture?at_us=bad&tolerance_us=999999999"),
            format!("/v0/cameras/{CAM_B}/picture?at_us=bad"),
            format!(
                "/v0/cameras/{CAM_A}/pictures?start_us=0&end_us={}",
                20 * SEC
            ),
            format!("/v0/cameras/{CAM_A}/pictures?start_us=bad&limit=0"),
            format!("/v0/cameras/{CAM_B}/pictures?start_us=bad"),
        ] {
            let r = h.get_bearer(&live_only, &target, &[]).await;
            assert_eq!(r.status, 404, "{target}");
            assert_eq!(r.json()["code"], "not_found", "{target}");
        }

        let playback = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_A),
                live: false,
                playback: true,
                sound: false,
                talk: false,
            }])
            .await;
        let pic = h
            .get_bearer(
                &playback,
                &format!("/v0/cameras/{CAM_A}/picture?at_us={}", 10 * SEC),
                &[],
            )
            .await;
        assert_eq!(pic.status, 200);
        assert_eq!(pic.body.as_ref(), b"pic-a");

        let list = h
            .get_bearer(
                &playback,
                &format!(
                    "/v0/cameras/{CAM_A}/pictures?start_us=0&end_us={}",
                    20 * SEC
                ),
                &[],
            )
            .await;
        assert_eq!(list.status, 200);
    }

    #[tokio::test]
    async fn validation_missing_files_and_extreme_times() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let snap = h.add_snapshot(
            CAM_A,
            10 * SEC,
            "image/webp",
            vec![Image {
                width: 320,
                height: 180,
                bytes: b"snap-bytes".to_vec(),
            }],
        );
        let snap_str = snap.hyphenated().to_string();
        h.add_preview(CAM_A, 10 * SEC, 320, "image/webp", b"prev-bytes");

        // Malformed path IDs and query parameters give 400.
        for target in [
            "/v0/snapshots/not-a-uuid".to_owned(),
            format!("/v0/snapshots/{snap_str}?width=abc"),
            format!("/v0/snapshots/{snap_str}?width=-1"),
            format!("/v0/snapshots/{snap_str}?width="),
            "/v0/cameras/not-a-uuid/picture?at_us=0".to_owned(),
            format!("/v0/cameras/{CAM_A}/picture"),
            format!("/v0/cameras/{CAM_A}/picture?at_us=abc"),
            format!("/v0/cameras/{CAM_A}/picture?at_us=0&width=abc"),
            format!("/v0/cameras/{CAM_A}/picture?at_us=0&width=-5"),
            format!("/v0/cameras/{CAM_A}/picture?at_us=0&tolerance_us=-1"),
            format!("/v0/cameras/{CAM_A}/picture?at_us=0&tolerance_us=abc"),
            "/v0/cameras/not-a-uuid/pictures?start_us=0&end_us=1".to_owned(),
            format!("/v0/cameras/{CAM_A}/pictures?start_us=0"),
            format!("/v0/cameras/{CAM_A}/pictures?start_us=0&end_us=abc"),
            format!("/v0/cameras/{CAM_A}/pictures?start_us=0&end_us=10&limit=abc"),
        ] {
            let r = h.get_owner(&target, &[]).await;
            assert_eq!(r.status, 400, "{target}");
            assert_eq!(r.json()["code"], "malformed", "{target}");
        }

        // width=0 gives 422 on both snapshot (when existing) and picture.
        for target in [
            format!("/v0/snapshots/{snap_str}?width=0"),
            format!("/v0/cameras/{CAM_A}/picture?at_us=0&width=0"),
        ] {
            let r = h.get_owner(&target, &[]).await;
            assert_eq!(r.status, 422, "{target}");
            assert_eq!(r.json()["code"], "invalid_value", "{target}");
        }

        // Missing snapshot gives 404 even when query is malformed or width=0.
        let missing = Uuid::new_v4().hyphenated().to_string();
        for target in [
            format!("/v0/snapshots/{missing}"),
            format!("/v0/snapshots/{missing}?width=0"),
            format!("/v0/snapshots/{missing}?width=abc"),
        ] {
            let r = h.get_owner(&target, &[]).await;
            assert_eq!(r.status, 404, "{target}");
            assert_eq!(r.json()["code"], "not_found", "{target}");
        }

        // Extreme timestamps near portable limits must not overflow.
        for at_us in [MAX_EXACT, -MAX_EXACT] {
            let r = h
                .get_owner(
                    &format!("/v0/cameras/{CAM_A}/picture?at_us={at_us}&tolerance_us=300000000"),
                    &[],
                )
                .await;
            assert_eq!(r.status, 404, "at_us={at_us}");
            assert_eq!(r.json()["code"], "not_found");
        }

        // Stored pack files missing on disk, in a directory that still holds the store's marker, answer 404
        // not_found; with the whole directory gone (its volume away) they answer 503 unavailable.
        for packs in ["preview", "snapshot"] {
            std::fs::remove_dir_all(h.image_root.join(packs)).unwrap();
        }
        assert!(h.image_root.join(".sw-images").is_file());
        for (status, code) in [(404, "not_found"), (503, "unavailable")] {
            let snap_missing_bytes = h.get_owner(&format!("/v0/snapshots/{snap_str}"), &[]).await;
            assert_eq!(snap_missing_bytes.status, status);
            assert_eq!(snap_missing_bytes.json()["code"], code);

            let pic_missing_bytes = h
                .get_owner(
                    &format!("/v0/cameras/{CAM_A}/picture?at_us={}", 10 * SEC),
                    &[],
                )
                .await;
            assert_eq!(pic_missing_bytes.status, status);
            assert_eq!(pic_missing_bytes.json()["code"], code);
            let _ = std::fs::remove_dir_all(&h.image_root);
        }
    }

    /// A snapshot's camera grant is checked from the database before any picture is read, so
    /// with the image directory away an unknown snapshot and a hidden one both answer 404 `not_found`, and only a caller
    /// who may see it learns that its picture is unavailable.
    #[tokio::test]
    async fn a_hidden_snapshot_answers_as_an_unknown_one_while_the_directory_is_away() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        h.add_camera(CAM_B, "Back").await;
        let snap = h.add_snapshot(
            CAM_A,
            10 * SEC,
            "image/webp",
            vec![Image {
                width: 640,
                height: 360,
                bytes: b"cam-a-snap".to_vec(),
            }],
        );
        let other_viewer = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_B),
                live: true,
                playback: true,
                sound: false,
                talk: false,
            }])
            .await;
        std::fs::remove_dir_all(&h.image_root).unwrap();
        let unknown = Uuid::new_v4();
        for target in [
            format!("/v0/snapshots/{}", snap.hyphenated()),
            format!("/v0/snapshots/{}?subject=true", snap.hyphenated()),
            format!("/v0/snapshots/{}", unknown.hyphenated()),
        ] {
            let r = h.get_bearer(&other_viewer, &target, &[]).await;
            assert_eq!(
                (r.status, r.json()["code"].clone()),
                (404, json!("not_found")),
                "{target}"
            );
        }
        let r = h
            .get_owner(&format!("/v0/snapshots/{}", snap.hyphenated()), &[])
            .await;
        assert_eq!(
            (r.status, r.json()["code"].clone()),
            (503, json!("unavailable"))
        );
    }

    /// A picture is read only while the server's last look found the image directory holding
    /// the store's marker; otherwise `/picture` and `/snapshots` answer 503 `unavailable` without reading, and the list of
    /// stored times, from the database, still answers.
    #[tokio::test]
    async fn pictures_are_read_only_while_the_last_look_verified_the_directory() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let snap = h.add_snapshot(
            CAM_A,
            10 * SEC,
            "image/webp",
            vec![Image {
                width: 640,
                height: 360,
                bytes: b"cam-a-snap".to_vec(),
            }],
        );
        h.add_preview(CAM_A, 10 * SEC, 320, "image/webp", b"cam-a-pic");
        let picture = format!("/v0/cameras/{CAM_A}/picture?at_us={}", 10 * SEC);
        let snapshot = format!("/v0/snapshots/{}", snap.hyphenated());
        for target in [&picture, &snapshot] {
            assert_eq!(h.get_owner(target, &[]).await.status, 200, "{target}");
        }
        h.images_ready
            .store(false, std::sync::atomic::Ordering::Release);
        for target in [&picture, &snapshot] {
            let r = h.get_owner(target, &[]).await;
            assert_eq!(
                (r.status, r.json()["code"].clone()),
                (503, json!("unavailable")),
                "{target}"
            );
        }
        let times = h
            .get_owner(
                &format!(
                    "/v0/cameras/{CAM_A}/pictures?start_us=0&end_us={}",
                    20 * SEC
                ),
                &[],
            )
            .await;
        assert_eq!(times.status, 200);
    }

    #[tokio::test]
    async fn unavailable_without_analysis_routes() {
        let h = Harness::new(false).await;
        h.add_camera(CAM_A, "Front").await;
        let snap = Uuid::new_v4().hyphenated().to_string();
        for target in [
            format!("/v0/snapshots/{snap}"),
            format!("/v0/cameras/{CAM_A}/picture?at_us=0"),
            format!("/v0/cameras/{CAM_A}/pictures?start_us=0&end_us=10"),
        ] {
            let r = h.get_owner(&target, &[]).await;
            assert_eq!(r.status, 503, "{target}");
            assert_eq!(r.json()["code"], "unavailable", "{target}");
            assert_eq!(r.header("cache-control"), Some("no-store"));
            assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
        }
    }

    /// Told when a call starts, and waited on before it goes on.
    type Hold = (
        Mutex<std::sync::mpsc::Sender<()>>,
        Mutex<std::sync::mpsc::Receiver<()>>,
    );

    /// A maker of main-stream renditions `width` wide (16:9) that notes the picture it was asked to decode, and, when
    /// held, says it started and waits for a release.
    struct Rendering {
        width: u16,
        asked: Mutex<Vec<(u64, i64, usize, u64)>>,
        hold: Option<Hold>,
    }

    impl Rendering {
        fn new(width: u16) -> Arc<Rendering> {
            Arc::new(Rendering {
                width,
                asked: Mutex::new(Vec::new()),
                hold: None,
            })
        }
        fn held(
            width: u16,
        ) -> (
            Arc<Rendering>,
            std::sync::mpsc::Receiver<()>,
            std::sync::mpsc::Sender<()>,
        ) {
            let (release, held) = std::sync::mpsc::channel();
            let (started, starts) = std::sync::mpsc::channel();
            let maker = Arc::new(Rendering {
                width,
                asked: Mutex::new(Vec::new()),
                hold: Some((Mutex::new(started), Mutex::new(held))),
            });
            (maker, starts, release)
        }
    }

    impl crate::FrameMaker for Rendering {
        fn make(
            &self,
            _key: &sw_media::AccessUnit,
            _aspect: Option<&str>,
        ) -> std::result::Result<crate::FrameImage, String> {
            Ok(crate::FrameImage {
                width: 640,
                height: 360,
                media_type: "image/webp",
                bytes: b"frame".to_vec(),
            })
        }

        fn rendition(
            &self,
            units: &[sw_media::AccessUnit],
            target: usize,
            _aspect: f32,
            _deadline: std::time::Instant,
        ) -> std::result::Result<crate::FrameImage, String> {
            if let Some((started, release)) = &self.hold {
                let _ = started.lock().unwrap().send(());
                let _ = release.lock().unwrap().recv();
            }
            let wanted = &units[target];
            self.asked.lock().unwrap().push((
                units[0].sequence,
                wanted.wall_us,
                units.len(),
                wanted.sequence,
            ));
            Ok(crate::FrameImage {
                width: self.width,
                height: self.width / 16 * 9,
                media_type: "image/webp",
                bytes: format!("main-{}-{}", self.width, wanted.sequence).into_bytes(),
            })
        }
    }

    // In the past, so footage not found for it is gone rather than not recorded yet.
    const MAIN_T0: i64 = 1_700_000_000_000_000;

    fn main_unit(sequence: u64, key: bool, wall_us: i64) -> sw_media::AccessUnit {
        sw_media::AccessUnit {
            data: Bytes::from_static(b"picture"),
            parameters: Arc::new(sw_media::Parameters {
                codec: sw_media::Codec::H264,
                sample_entry: Default::default(),
                width: 1920,
                height: 1080,
            }),
            key,
            wall_us,
            arrival_us: wall_us,
            camera_tick: 0,
            sequence,
            nominal_ticks: 9000,
        }
    }

    impl Harness {
        /// Makes renditions with `maker` and stores them in the harness's store.
        fn set_renditions(&self, maker: Arc<Rendering>) {
            self.server.set_frame_maker(maker);
            let store = self.store.clone();
            self.server.set_rendition_store(Arc::new(
                move |id, image: crate::FrameImage, deadline| {
                    store
                        .lock()
                        .unwrap()
                        .append_rendition(
                            id,
                            Image {
                                width: image.width,
                                height: image.height,
                                bytes: image.bytes,
                            },
                            MAIN_T0 + 3_600 * SEC,
                            deadline,
                        )
                        .map_err(|e| e.to_string())
                },
            ));
        }

        /// The camera's recorded stream name.
        async fn stream_name(&self, camera: &str) -> String {
            let camera = id(camera);
            self.server
                .shared()
                .database(move |c| {
                    c.authorized(Credential::Owner, "unix", |a| a.archive_name(&camera))
                })
                .await
                .unwrap()
        }

        /// The camera's main stream on the packet ring: a key every 2 s from `MAIN_T0`, pictures every 100 ms, for
        /// 4 s.
        async fn publish_main(&self, camera: &str) -> sw_ingest::PacketBus {
            let name = self.stream_name(camera).await;
            let key = sw_media::StreamKey::new(&name, sw_media::StreamKind::Main).unwrap();
            let bus = sw_ingest::PacketBus::new(0);
            for n in 0..40u64 {
                bus.publish(main_unit(n + 1, n % 20 == 0, MAIN_T0 + n as i64 * SEC / 10));
            }
            self.server
                .shared()
                .recorder
                .publish([(key.to_string(), bus.clone())].into(), vec![]);
            bus
        }

        fn snapshot_640(&self, camera: &str, at_us: i64) -> Uuid {
            self.add_snapshot(
                camera,
                at_us,
                "image/webp",
                vec![
                    Image {
                        width: 320,
                        height: 180,
                        bytes: b"own-320".to_vec(),
                    },
                    Image {
                        width: 640,
                        height: 360,
                        bytes: b"own-640".to_vec(),
                    },
                ],
            )
        }
    }

    #[tokio::test]
    async fn the_main_capability_is_listed_only_where_renditions_can_be_made_and_kept() {
        let without = Harness::new(true).await;
        let info = without.get_owner("/v0/info", &[]).await.json();
        assert!(
            !info["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c == "snapshots.main")
        );
        let with = Harness::new(true).await;
        with.set_renditions(Rendering::new(1920));
        let info = with.get_owner("/v0/info", &[]).await.json();
        assert!(
            info["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c == "snapshots.main")
        );
        let no_analysis = Harness::new(false).await;
        no_analysis.set_renditions(Rendering::new(1920));
        let info = no_analysis.get_owner("/v0/info", &[]).await.json();
        assert!(
            !info["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c == "snapshots.main")
        );
    }

    #[tokio::test]
    async fn a_wide_ask_makes_the_rendition_from_the_ring_and_serves_it() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let maker = Rendering::new(1920);
        h.set_renditions(maker.clone());
        h.publish_main(CAM_A).await;
        // Between the pictures at 2.5 s and 2.6 s, nearer the first: its decode starts at the key at 2 s.
        let snap = h.snapshot_640(CAM_A, MAIN_T0 + 2_540_000);
        let path = format!("/v0/snapshots/{}?width=1920", snap.hyphenated());
        let r = h.get_owner(&path, &[]).await;
        assert_eq!(r.status, 200);
        assert_eq!(r.body.as_ref(), b"main-1920-26");
        assert_eq!(r.header("x-snapshot-rendition"), Some("main"));
        assert_eq!(r.header("cache-control"), Some("private, no-cache"));
        assert_eq!(
            r.header("etag"),
            Some(
                format!(
                    "\"{}.1920.{}\"",
                    snap.hyphenated(),
                    sha256_hex_prefix(b"main-1920-26", 8)
                )
                .as_str()
            )
        );
        assert_eq!(
            *maker.asked.lock().unwrap(),
            vec![(21, MAIN_T0 + 2_500_000, 6, 26)]
        );
        // Kept: served again without another decode, and the snapshot's own widths are unchanged.
        let again = h.get_owner(&path, &[]).await;
        assert_eq!(again.body.as_ref(), b"main-1920-26");
        assert_eq!(maker.asked.lock().unwrap().len(), 1);
        let own = h
            .get_owner(
                &format!("/v0/snapshots/{}?width=640", snap.hyphenated()),
                &[],
            )
            .await;
        assert_eq!(own.body.as_ref(), b"own-640");
        assert_eq!(own.header("x-snapshot-rendition"), None);
        let small = h
            .get_owner(
                &format!("/v0/snapshots/{}?width=320", snap.hyphenated()),
                &[],
            )
            .await;
        assert_eq!(small.body.as_ref(), b"own-320");
        // A width between the two serves the rendition too.
        let between = h
            .get_owner(
                &format!("/v0/snapshots/{}?width=1000", snap.hyphenated()),
                &[],
            )
            .await;
        assert_eq!(between.body.as_ref(), b"main-1920-26");
    }

    #[tokio::test]
    async fn an_ask_at_or_below_the_snapshot_width_makes_nothing() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let maker = Rendering::new(1920);
        h.set_renditions(maker.clone());
        h.publish_main(CAM_A).await;
        let snap = h.snapshot_640(CAM_A, MAIN_T0 + 2_500_000);
        for query in ["", "?width=640", "?width=320"] {
            let r = h
                .get_owner(&format!("/v0/snapshots/{}{query}", snap.hyphenated()), &[])
                .await;
            assert_eq!(r.header("x-snapshot-rendition"), None, "{query}");
            assert_ne!(r.body.as_ref(), b"main-1920-26", "{query}");
        }
        assert!(maker.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_rendition_no_wider_than_the_snapshot_is_not_kept() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let maker = Rendering::new(640);
        h.set_renditions(maker.clone());
        h.publish_main(CAM_A).await;
        let snap = h.snapshot_640(CAM_A, MAIN_T0 + 2_500_000);
        let path = format!("/v0/snapshots/{}?width=1920", snap.hyphenated());
        let r = h.get_owner(&path, &[]).await;
        assert_eq!(r.body.as_ref(), b"own-640");
        assert_eq!(r.header("x-snapshot-rendition"), Some("none"));
        assert_eq!(r.header("cache-control"), Some("private, no-cache"));
        let reader = h.store.lock().unwrap().reader().unwrap();
        assert_eq!(
            reader.snapshot_source(snap).unwrap().unwrap().sizes,
            vec![(320, 180), (640, 360)]
        );
        // Remembered for a while: asked again, it is not made again.
        let again = h.get_owner(&path, &[]).await;
        assert_eq!(again.header("x-snapshot-rendition"), Some("none"));
        assert_eq!(maker.asked.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn without_the_footage_the_answer_is_the_snapshot_saying_so() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let maker = Rendering::new(1920);
        h.set_renditions(maker.clone());
        // No ring for the camera, and no storage location holding it.
        let snap = h.snapshot_640(CAM_A, MAIN_T0 + 2_500_000);
        let path = format!("/v0/snapshots/{}?width=1920", snap.hyphenated());
        for _ in 0..2 {
            let r = h.get_owner(&path, &[]).await;
            assert_eq!(r.status, 200);
            assert_eq!(r.body.as_ref(), b"own-640");
            assert_eq!(r.header("x-snapshot-rendition"), Some("footage_gone"));
            assert_eq!(r.header("cache-control"), Some("private, no-cache"));
            assert_eq!(
                r.header("etag"),
                Some(
                    format!(
                        "\"{}.640.{}\"",
                        snap.hyphenated(),
                        sha256_hex_prefix(b"own-640", 8)
                    )
                    .as_str()
                )
            );
        }
        // The ring moved on past the moment: also gone.
        let bus = h.publish_main(CAM_A).await;
        let early = h.snapshot_640(CAM_A, MAIN_T0 - 5 * SEC);
        let r = h
            .get_owner(
                &format!("/v0/snapshots/{}?width=1920", early.hyphenated()),
                &[],
            )
            .await;
        assert_eq!(r.header("x-snapshot-rendition"), Some("footage_gone"));
        drop(bus);
        assert!(maker.asked.lock().unwrap().is_empty());
    }

    // Two threads: the test waits on the maker's channel while the worker goes on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_rendition_answers_the_snapshot_at_once_and_is_served_once_made() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let (maker, starts, release) = Rendering::held(1920);
        h.set_renditions(maker.clone());
        h.publish_main(CAM_A).await;
        let first = h.snapshot_640(CAM_A, MAIN_T0 + 2_500_000);
        let second = h.snapshot_640(CAM_A, MAIN_T0 + 3_000_000);
        let first_path = format!("/v0/snapshots/{}?width=1920", first.hyphenated());
        let second_path = format!("/v0/snapshots/{}?width=1920", second.hyphenated());
        // The first ask waits a short while for the rendition it started, then answers the snapshot's own width.
        let started = std::time::Instant::now();
        let r = h.get_owner(&first_path, &[]).await;
        assert!(started.elapsed() >= crate::renditions::WAIT);
        assert_eq!(r.body.as_ref(), b"own-640");
        assert_eq!(r.header("x-snapshot-rendition"), Some("pending"));
        assert_eq!(r.header("cache-control"), Some("private, no-cache"));
        starts
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        // While one is being made, another snapshot's ask answers at once and is made afterwards.
        let started = std::time::Instant::now();
        let busy = h.get_owner(&second_path, &[]).await;
        assert!(started.elapsed() < crate::renditions::WAIT);
        assert_eq!(busy.body.as_ref(), b"own-640");
        assert_eq!(busy.header("x-snapshot-rendition"), Some("pending"));
        let again = h.get_owner(&first_path, &[]).await;
        assert_eq!(again.header("x-snapshot-rendition"), Some("pending"));
        release.send(()).unwrap();
        starts
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        release.send(()).unwrap();
        let mut served = (None, None);
        for _ in 0..200 {
            let a = h.get_owner(&first_path, &[]).await;
            let b = h.get_owner(&second_path, &[]).await;
            served = (
                a.header("x-snapshot-rendition").map(str::to_owned),
                b.header("x-snapshot-rendition").map(str::to_owned),
            );
            if served == (Some("main".into()), Some("main".into())) {
                assert_eq!(a.body.as_ref(), b"main-1920-26");
                assert_eq!(b.body.as_ref(), b"main-1920-31");
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(served, (Some("main".into()), Some("main".into())));
        assert_eq!(maker.asked.lock().unwrap().len(), 2);
    }

    /// A rendition held in its decode past its time limit keeps the one rendition slot until the
    /// decode ends, so the next rendition waits and a camera frame still gets the other decoder permit; once let go it
    /// stores nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_rendition_past_its_limit_keeps_its_slot_until_its_decode_ends_and_stores_nothing() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let (maker, starts, release) = Rendering::held(1920);
        h.set_renditions(maker.clone());
        let shared = h.server.shared();
        shared
            .renditions
            .set_limit(std::time::Duration::from_millis(300));
        h.publish_main(CAM_A).await;
        let first = h.snapshot_640(CAM_A, MAIN_T0 + 2_500_000);
        let second = h.snapshot_640(CAM_A, MAIN_T0 + 3_000_000);
        let path = |snap: Uuid| format!("/v0/snapshots/{}?width=1920", snap.hyphenated());
        // The first is held in its decode, and is still being made when its ask stops waiting, past its limit.
        let r = h.get_owner(&path(first), &[]).await;
        assert_eq!(r.header("x-snapshot-rendition"), Some("pending"));
        starts
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let r = h.get_owner(&path(second), &[]).await;
        assert_eq!(r.header("x-snapshot-rendition"), Some("pending"));
        // Well past the first's limit, the second has not started: the first still holds the slot.
        assert!(
            starts
                .recv_timeout(std::time::Duration::from_millis(700))
                .is_err(),
            "a second rendition started while the first was still decoding"
        );
        let r = h.get_owner(&path(first), &[]).await;
        assert_eq!(r.header("x-snapshot-rendition"), Some("pending"));
        // A camera frame is made meanwhile, with the other decoder permit.
        let sub = sw_media::StreamKey::new(&h.stream_name(CAM_A).await, sw_media::StreamKind::Sub)
            .unwrap();
        let bus = sw_ingest::PacketBus::new(0);
        let now = sw_ingest::wall_clock_us();
        bus.publish(main_unit(1, true, now - 100_000));
        bus.publish(main_unit(2, false, now));
        let frame = shared
            .frames
            .frame(&sub, Some(&bus), None, crate::frames::Now::current())
            .await;
        assert_eq!(
            frame.map(|f| f.image.bytes.clone()),
            Some(b"frame".to_vec())
        );
        // Let go, the first ends past its limit and stores nothing; then the second starts.
        release.send(()).unwrap();
        starts
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        release.send(()).unwrap();
        let mut said = None;
        for _ in 0..200 {
            said = h
                .get_owner(&path(first), &[])
                .await
                .header("x-snapshot-rendition")
                .map(str::to_owned);
            if said.as_deref() != Some("pending") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(said.as_deref(), Some("none"));
        let reader = h.store.lock().unwrap().reader().unwrap();
        assert_eq!(
            reader.snapshot_source(first).unwrap().unwrap().sizes,
            vec![(320, 180), (640, 360)]
        );
    }

    /// A held timed decode at the shared low-priority
    /// gate must never block a rendition past its deadline. The first rendition settles at its
    /// deadline with `none` (leaving no waiter on the gate), a queued second rendition is not held
    /// behind it once the timed decode releases, and a thumbnail still completes on the other
    /// decoder permit meanwhile.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_held_timed_decode_never_blocks_a_rendition_past_its_deadline() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let maker = Rendering::new(1920);
        h.set_renditions(maker.clone());
        let shared = h.server.shared();
        shared
            .renditions
            .set_limit(std::time::Duration::from_millis(200));
        h.publish_main(CAM_A).await;
        let first = h.snapshot_640(CAM_A, MAIN_T0 + 2_500_000);
        let second = h.snapshot_640(CAM_A, MAIN_T0 + 3_000_000);
        let path = |snap: Uuid| format!("/v0/snapshots/{}?width=1920", snap.hyphenated());

        // Hold the shared low-priority permit, simulating a timed-still decode held past the
        // rendition's 200 ms deadline.
        let timed_permit = h
            .server
            .acquire_low_priority_decoder()
            .await
            .expect("timed permit");

        // Start a real rendition request for `first` in the background, queue `second` behind it,
        // and verify a preview frame thumbnail still completes on the other decoder permit.
        let p1 = path(first);
        let p2 = path(second);
        let first_req = h.get_owner(&p1, &[]);
        tokio::pin!(first_req);

        // Give `first` a moment to start and reach the shared gate, then queue `second` and ask
        // for a camera thumbnail while the timed decode is still held.
        let second_resp = async {
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            let r2 = h.get_owner(&p2, &[]).await;
            assert_eq!(r2.header("x-snapshot-rendition"), Some("pending"));

            let sub =
                sw_media::StreamKey::new(&h.stream_name(CAM_A).await, sw_media::StreamKind::Sub)
                    .unwrap();
            let bus = sw_ingest::PacketBus::new(0);
            let now = sw_ingest::wall_clock_us();
            bus.publish(main_unit(1, true, now - 100_000));
            bus.publish(main_unit(2, false, now));
            let frame = shared
                .frames
                .frame(&sub, Some(&bus), None, crate::frames::Now::current())
                .await;
            assert_eq!(
                frame.map(|f| f.image.bytes.clone()),
                Some(b"frame".to_vec()),
                "preview frame thumbnail must complete on the other decoder while timed decode is held"
            );
        };

        // Run `first_req` concurrently with queuing `second` + thumbnail; `first_req` must settle
        // at its 200 ms deadline (well under 800 ms) while `timed_permit` is STILL held.
        let (r1, ()) = tokio::time::timeout(std::time::Duration::from_millis(800), async {
            tokio::join!(&mut first_req, second_resp)
        })
        .await
        .expect("first rendition waited at the shared gate past its deadline");

        assert_eq!(
            r1.header("x-snapshot-rendition"),
            Some("none"),
            "first rendition past deadline at shared gate must answer none"
        );
        assert!(
            maker.asked.lock().unwrap().is_empty(),
            "first rendition must never enter the decoder after timing out at the gate"
        );

        // Release the timed decode right after `first` settled: `second` must not be held behind
        // `first` and must complete with its 1920px rendition.
        drop(timed_permit);

        let mut second_state = None;
        for _ in 0..80 {
            let r2 = h.get_owner(&p2, &[]).await;
            second_state = r2.header("x-snapshot-rendition").map(str::to_owned);
            if second_state.as_deref() == Some("main") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(
            second_state.as_deref(),
            Some("main"),
            "second rendition must succeed once the timed decode releases"
        );
        assert_eq!(maker.asked.lock().unwrap().len(), 1);
        let reader = h.store.lock().unwrap().reader().unwrap();
        assert_eq!(
            reader.snapshot_source(first).unwrap().unwrap().sizes,
            vec![(320, 180), (640, 360)],
            "first rendition must store nothing"
        );
        assert!(
            reader
                .snapshot_source(second)
                .unwrap()
                .unwrap()
                .sizes
                .iter()
                .any(|(w, _)| *w == 1920),
            "second rendition must store its 1920px width"
        );
    }

    /// A caller whose playback grant is withdrawn (live kept) while its ask waits for the rendition
    /// gets 404, as for an unknown snapshot, whether the wait ends with the rendition or without it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn playback_withdrawn_during_the_wait_answers_as_an_unknown_snapshot() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let (maker, starts, release) = Rendering::held(1920);
        h.set_renditions(maker.clone());
        h.publish_main(CAM_A).await;
        let grants = |playback| {
            vec![PutGrant {
                camera_id: id(CAM_A),
                live: true,
                playback,
                sound: false,
                talk: false,
            }]
        };
        let (token, user, mut version) = h.issue_viewer(grants(true)).await;
        let starts = Arc::new(Mutex::new(starts));
        // Let go at once, the decode ends within the wait (the rendition); held, the wait ends first (`pending`).
        for (n, let_go) in [(0, true), (1, false)] {
            let snap = h.snapshot_640(CAM_A, MAIN_T0 + 2_500_000 + n * 500_000);
            let path = format!("/v0/snapshots/{}?width=1920", snap.hyphenated());
            let started = starts.clone();
            let withdraw = async {
                tokio::task::spawn_blocking(move || {
                    started
                        .lock()
                        .unwrap()
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .unwrap()
                })
                .await
                .unwrap();
                let version = h.set_viewer_grants(&user, version, grants(false)).await;
                if let_go {
                    release.send(()).unwrap();
                }
                version
            };
            let (reply, withdrawn) = tokio::join!(h.get_bearer(&token, &path, &[]), withdraw);
            assert_eq!(reply.status, 404, "case {n}");
            assert_eq!(reply.header("x-snapshot-rendition"), None, "case {n}");
            if !let_go {
                release.send(()).unwrap();
            }
            version = h.set_viewer_grants(&user, withdrawn, grants(true)).await;
        }
    }

    /// Playback withdrawn (live kept) while the final picture read runs after a rendition
    /// finishes answers 404 as for an unknown snapshot, whether that read succeeds (200 or 304) or fails.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn playback_withdrawn_during_the_final_picture_read_answers_as_an_unknown_snapshot() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        h.set_renditions(Rendering::new(1920));
        h.publish_main(CAM_A).await;
        let grants = |playback| {
            vec![PutGrant {
                camera_id: id(CAM_A),
                live: true,
                playback,
                sound: false,
                talk: false,
            }]
        };
        let (token, user, mut version) = h.issue_viewer(grants(true)).await;
        // Cases: (0) 200 after final read succeeds, (1) 304 if-none-match after final read succeeds,
        // (2) 503 if final read fails — all three must answer 404 once playback is withdrawn.
        for (n, extra_headers, fail_read) in [
            (0, vec![], false),
            (1, vec![("If-None-Match", "*")], false),
            (2, vec![], true),
        ] {
            let snap = h.snapshot_640(CAM_A, MAIN_T0 + 2_500_000 + n * 500_000);
            let path = format!("/v0/snapshots/{}?width=1920", snap.hyphenated());
            let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let entered_tx = Mutex::new(Some(entered_tx));
            let release_rx = Mutex::new(release_rx);
            let calls = std::sync::atomic::AtomicUsize::new(0);
            let reader_store = h.store.clone();
            let ready = h.images_ready.clone();
            h.server.set_analysis(AnalysisRoutes {
                images_ready: Arc::new(move || ready.load(std::sync::atomic::Ordering::Acquire)),
                reader: Arc::new(move || {
                    // Calls: (1) snapshot_camera, (2) initial snapshot_image, (3) rendition's snapshot_source,
                    // (4) final snapshot_image after the rendition finished.
                    if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 3 {
                        if let Some(tx) = entered_tx.lock().unwrap().take() {
                            let _ = tx.send(());
                        }
                        let _ = release_rx
                            .lock()
                            .unwrap()
                            .recv_timeout(std::time::Duration::from_secs(5));
                        if fail_read {
                            return Err(sw_analysis_store::StoreError::Io(std::io::Error::other(
                                "injected final read failure",
                            )));
                        }
                    }
                    reader_store.lock().unwrap().reader()
                }),
                timed_reader: None,
                timezone: "Etc/UTC".to_owned(),
            });
            let withdraw = async {
                tokio::task::spawn_blocking(move || {
                    entered_rx
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .unwrap();
                })
                .await
                .unwrap();
                let withdrawn = h.set_viewer_grants(&user, version, grants(false)).await;
                release_tx.send(()).unwrap();
                withdrawn
            };
            let (reply, withdrawn) =
                tokio::join!(h.get_bearer(&token, &path, &extra_headers), withdraw);
            assert_eq!(reply.status, 404, "case {n}");
            assert_eq!(reply.header("x-snapshot-rendition"), None, "case {n}");
            version = h.set_viewer_grants(&user, withdrawn, grants(true)).await;
        }
    }

    /// Only an answer whose bytes can never change for its URL is immutable. Without a width, or
    /// with one past every stored width, the answer may become the rendition once one is stored: it is revalidated
    /// (`no-cache`, a strong ETag naming the served width, 304 while unchanged) and after the rendition the same URL
    /// answers it.
    #[tokio::test]
    async fn an_answer_a_rendition_could_replace_is_revalidated() {
        const IMMUTABLE: Option<&str> = Some("private, max-age=31536000, immutable");
        const REVALIDATED: Option<&str> = Some("private, no-cache");
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        h.set_renditions(Rendering::new(1920));
        h.publish_main(CAM_A).await;
        let snap = h.add_snapshot(
            CAM_A,
            MAIN_T0 + 2_500_000,
            "image/webp",
            vec![Image {
                width: 320,
                height: 180,
                bytes: b"own-320".to_vec(),
            }],
        );
        let path = |query: &str| format!("/v0/snapshots/{}{query}", snap.hyphenated());
        let own = format!(
            "\"{}.320.{}\"",
            snap.hyphenated(),
            sha256_hex_prefix(b"own-320", 8)
        );
        let main = format!(
            "\"{}.1920.{}\"",
            snap.hyphenated(),
            sha256_hex_prefix(b"main-1920-26", 8)
        );
        for query in ["", "?width=640"] {
            let r = h.get_owner(&path(query), &[]).await;
            assert_eq!(r.body.as_ref(), b"own-320", "{query}");
            assert_eq!(r.header("cache-control"), REVALIDATED, "{query}");
            assert_eq!(r.header("etag"), Some(own.as_str()), "{query}");
            let unchanged = h
                .get_owner(&path(query), &[("If-None-Match", own.as_str())])
                .await;
            assert_eq!(unchanged.status, 304, "{query}");
            assert_eq!(unchanged.header("cache-control"), REVALIDATED, "{query}");
        }
        // A width the stored 320 covers can never be answered by anything else.
        let small = h.get_owner(&path("?width=200"), &[]).await;
        assert_eq!(small.header("cache-control"), IMMUTABLE);
        // The rendition is made and stored; the same URLs, asked again with what they had, answer it, revalidated with
        // a byte-derived ETag.
        let made = h.get_owner(&path("?width=1920"), &[]).await;
        assert_eq!(made.header("x-snapshot-rendition"), Some("main"));
        assert_eq!(made.header("cache-control"), REVALIDATED);
        for query in ["", "?width=640"] {
            let r = h
                .get_owner(&path(query), &[("If-None-Match", own.as_str())])
                .await;
            assert_eq!(r.status, 200, "{query}");
            assert_eq!(r.body.as_ref(), b"main-1920-26", "{query}");
            assert_eq!(r.header("etag"), Some(main.as_str()), "{query}");
            assert_eq!(r.header("cache-control"), REVALIDATED, "{query}");
        }
        let small = h.get_owner(&path("?width=200"), &[]).await;
        assert_eq!(small.body.as_ref(), b"own-320");
        assert_eq!(small.header("cache-control"), IMMUTABLE);
    }

    /// A rendition in a later day's pack can be removed by repair while the originals survive, and
    /// later regenerated with the same width and different bytes. Its URL therefore revalidates (`private, no-cache`)
    /// with a byte-derived ETag so neither falling back to the original nor replacing the rendition with different
    /// bytes ever returns a stale cached response or a false 304.
    #[tokio::test]
    async fn a_repaired_rendition_revalidates_and_does_not_reuse_the_old_etag() {
        const IMMUTABLE: Option<&str> = Some("private, max-age=31536000, immutable");
        const REVALIDATED: Option<&str> = Some("private, no-cache");
        const DAY: i64 = 86_400 * SEC;
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let snap = h.add_snapshot(
            CAM_A,
            10 * SEC,
            "image/webp",
            vec![
                Image {
                    width: 320,
                    height: 180,
                    bytes: b"own-320".to_vec(),
                },
                Image {
                    width: 640,
                    height: 360,
                    bytes: b"own-640".to_vec(),
                },
            ],
        );
        let far = std::time::Instant::now() + std::time::Duration::from_secs(3_600);
        // Store the first rendition in day 2's pack (separate from day 0's originals).
        assert!(
            h.store
                .lock()
                .unwrap()
                .append_rendition(
                    snap,
                    Image {
                        width: 1920,
                        height: 1080,
                        bytes: b"rendition-v1".to_vec(),
                    },
                    2 * DAY + 3_600 * SEC,
                    far,
                )
                .unwrap()
        );
        let path = |query: &str| format!("/v0/snapshots/{}{query}", snap.hyphenated());
        let first_wide = h.get_owner(&path("?width=1920"), &[]).await;
        assert_eq!(first_wide.status, 200);
        assert_eq!(first_wide.body.as_ref(), b"rendition-v1");
        assert_eq!(first_wide.header("x-snapshot-rendition"), Some("main"));
        assert_eq!(first_wide.header("cache-control"), REVALIDATED);
        let etag_v1 = first_wide.header("etag").unwrap().to_owned();
        let unchanged = h
            .get_owner(&path("?width=1920"), &[("If-None-Match", &etag_v1)])
            .await;
        assert_eq!(unchanged.status, 304);
        assert_eq!(unchanged.header("cache-control"), REVALIDATED);

        // Lose day 2's pack and run repair: the rendition row is removed while day 0's originals survive.
        let day2 = h
            .image_root
            .join(format!("snapshot/{CAM_A}/1970-01-03.pack"));
        std::fs::remove_file(&day2).unwrap();
        let repair = h.store.lock().unwrap().repair_packs().unwrap();
        assert_eq!(repair.missing_files, 1);

        // Asking the no-width URL with the old rendition ETag returns the surviving 640 original, revalidated.
        let after_loss = h.get_owner(&path(""), &[("If-None-Match", &etag_v1)]).await;
        assert_eq!(after_loss.status, 200);
        assert_eq!(after_loss.body.as_ref(), b"own-640");
        assert_eq!(after_loss.header("cache-control"), REVALIDATED);
        assert_ne!(after_loss.header("etag"), Some(etag_v1.as_str()));

        // A replacement rendition at the SAME width (1920) with DIFFERENT bytes is stored in day 3's pack.
        assert!(
            h.store
                .lock()
                .unwrap()
                .append_rendition(
                    snap,
                    Image {
                        width: 1920,
                        height: 1080,
                        bytes: b"rendition-v2".to_vec(),
                    },
                    3 * DAY + 3_600 * SEC,
                    far,
                )
                .unwrap()
        );
        // Conditional request with the old ETag must NOT return a false 304: it returns 200 with the new bytes and ETag.
        for query in ["?width=1920", ""] {
            let replaced = h
                .get_owner(&path(query), &[("If-None-Match", &etag_v1)])
                .await;
            assert_eq!(replaced.status, 200, "{query}");
            assert_eq!(replaced.body.as_ref(), b"rendition-v2", "{query}");
            assert_eq!(
                replaced.header("x-snapshot-rendition"),
                Some("main"),
                "{query}"
            );
            assert_eq!(replaced.header("cache-control"), REVALIDATED, "{query}");
            let etag_v2 = replaced.header("etag").unwrap().to_owned();
            assert_ne!(etag_v2, etag_v1, "{query}");
            let revalidated = h
                .get_owner(&path(query), &[("If-None-Match", &etag_v2)])
                .await;
            assert_eq!(revalidated.status, 304, "{query}");
            assert_eq!(revalidated.header("cache-control"), REVALIDATED, "{query}");
        }
        // Explicit original widths that a rendition can never replace stay immutable.
        for query in ["?width=640", "?width=320"] {
            let own = h.get_owner(&path(query), &[]).await;
            assert_eq!(own.header("cache-control"), IMMUTABLE, "{query}");
        }
    }

    #[tokio::test]
    async fn the_subject_crop_keeps_its_own_width() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let maker = Rendering::new(1920);
        h.set_renditions(maker.clone());
        h.publish_main(CAM_A).await;
        let snap = h.add_snapshot_with_subject(
            CAM_A,
            MAIN_T0 + 2_500_000,
            "image/webp",
            vec![Image {
                width: 640,
                height: 360,
                bytes: b"own-640".to_vec(),
            }],
            Some(NewSubject {
                region: sw_geom::Rect {
                    x: 0.1,
                    y: 0.1,
                    w: 0.5,
                    h: 0.5,
                },
                image: Image {
                    width: 256,
                    height: 256,
                    bytes: b"crop".to_vec(),
                },
            }),
        );
        let r = h
            .get_owner(
                &format!(
                    "/v0/snapshots/{}?width=1920&crop=subject",
                    snap.hyphenated()
                ),
                &[],
            )
            .await;
        assert_eq!(r.body.as_ref(), b"crop");
        assert_eq!(r.header("x-snapshot-rendition"), None);
        assert!(maker.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn if_none_match_weak_comparison_cases() {
        let etag = "\"abc.640\"";
        assert!(etag_list_weak_matches("*", etag));
        assert!(etag_list_weak_matches(" \t* \t", etag));
        assert!(etag_list_weak_matches("\"abc.640\"", etag));
        assert!(etag_list_weak_matches("\"other\", \"abc.640\"", etag));
        assert!(etag_list_weak_matches("\"a,b\", \"abc.640\"", etag));
        assert!(etag_list_weak_matches("W/\"abc.640\"", etag));
        assert!(etag_list_weak_matches("w/\"abc.640\"", etag));
        assert!(etag_list_weak_matches("W/\"abc.640\", \"other\"", etag));
        assert!(etag_list_weak_matches("W/\"a,b\", \"abc.640\"", etag));
        assert!(!etag_list_weak_matches("W/\"abc.320\"", etag));
        assert!(!etag_list_weak_matches("\"abc.320\"", etag));
        assert!(!etag_list_weak_matches("\"abc.640\" extra", etag));
        assert!(!etag_list_weak_matches("W/\"abc.640\" extra", etag));
        assert!(!etag_list_weak_matches("", etag));
        assert!(!etag_list_weak_matches("\"abc.640", etag));

        let mut headers = HeaderMap::new();
        headers.append(header::IF_NONE_MATCH, HeaderValue::from_static("\"old\""));
        headers.append(
            header::IF_NONE_MATCH,
            HeaderValue::from_static("W/\"abc.640\""),
        );
        assert!(if_none_match_weak(&headers, etag));
    }

    impl Harness {
        fn add_timed_still(&self, camera: &str, at_us: i64, width: u16, height: u16, bytes: &[u8]) {
            self.timed_store
                .lock()
                .unwrap()
                .append_timed_still(
                    camera,
                    at_us,
                    Image {
                        width,
                        height,
                        bytes: bytes.to_vec(),
                    },
                    "image/webp",
                )
                .unwrap();
        }

        async fn set_timed_stills_cadence(&self, camera_id: &str, every_s: u32) {
            let cam_id = id(camera_id);
            self.server
                .shared()
                .database(move |c| {
                    c.authorized(Credential::Owner, "unix", |a| {
                        let existing = a.resource(ResourceKind::Camera, &cam_id)?;
                        let mut body = existing.value;
                        body["settings"]["main"] = json!([
                            { "key": "timed_stills", "value": { "every_s": every_s } }
                        ]);
                        a.put_resource(
                            ResourceKind::Camera,
                            &cam_id,
                            Condition::Match(u64::from(existing.version)),
                            body,
                        )?;
                        Ok(())
                    })
                })
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn stills_timed_capability_follows_maker_and_analysis_routes() {
        // Without analysis routes or frame maker: no stills.timed.
        let h_none = Harness::new(false).await;
        let info = h_none.get_owner("/v0/info", &[]).await;
        assert_eq!(info.status, 200);
        let caps = info.json()["capabilities"].as_array().unwrap().clone();
        assert!(!caps.iter().any(|c| c == sw_api::STILLS_TIMED));

        // With analysis routes (even with analysis_available=false, i.e., no detector model),
        // still no stills.timed until frame maker is installed.
        let h = Harness::new(true).await;
        let info_before = h.get_owner("/v0/info", &[]).await.json();
        assert!(
            !info_before["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c == sw_api::STILLS_TIMED)
        );
        h.server.set_frame_maker(Rendering::new(1920));
        let info_after = h.get_owner("/v0/info", &[]).await.json();
        assert!(
            info_after["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c == sw_api::STILLS_TIMED)
        );
    }

    #[tokio::test]
    async fn timed_stills_list_pages_oldest_first_validates_cursors_and_works_when_images_away() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        h.add_timed_still(CAM_A, 10 * SEC, 1920, 1080, b"s10");
        h.add_timed_still(CAM_A, 40 * SEC, 1920, 1080, b"s40");
        h.add_timed_still(CAM_A, 70 * SEC, 1280, 720, b"s70");

        let p1 = h
            .get_owner(
                &format!(
                    "/v0/cameras/{CAM_A}/stills?from={}&to={}&limit=2",
                    0,
                    100 * SEC
                ),
                &[],
            )
            .await;
        assert_eq!(p1.status, 200);
        assert_eq!(p1.header("cache-control"), Some("private, no-cache"));
        let j1 = p1.json();
        assert_eq!(
            j1["items"],
            json!([
                { "time_us": 10 * SEC, "width": 1920, "height": 1080 },
                { "time_us": 40 * SEC, "width": 1920, "height": 1080 },
            ])
        );
        let cursor = j1["next_cursor"].as_str().expect("next_cursor").to_owned();

        // Works even while images volume is away (index-only read).
        h.images_ready
            .store(false, std::sync::atomic::Ordering::Release);
        let p2 = h
            .get_owner(
                &format!(
                    "/v0/cameras/{CAM_A}/stills?from={}&to={}&limit=2&cursor={cursor}",
                    0,
                    100 * SEC
                ),
                &[],
            )
            .await;
        assert_eq!(p2.status, 200);
        let j2 = p2.json();
        assert_eq!(
            j2["items"],
            json!([{ "time_us": 70 * SEC, "width": 1280, "height": 720 }])
        );
        assert!(j2["next_cursor"].is_null());

        // Bad range and bad limit -> 422; tampered or mismatched cursor -> 400 invalid_cursor.
        let bad_range = h
            .get_owner(
                &format!(
                    "/v0/cameras/{CAM_A}/stills?from={}&to={}",
                    50 * SEC,
                    50 * SEC
                ),
                &[],
            )
            .await;
        assert_eq!(bad_range.status, 422);
        let bad_limit = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/stills?from=0&to={}&limit=0", 100 * SEC),
                &[],
            )
            .await;
        assert_eq!(bad_limit.status, 422);
        let tampered = h
            .get_owner(
                &format!(
                    "/v0/cameras/{CAM_A}/stills?from=0&to={}&limit=2&cursor=s.bad",
                    100 * SEC
                ),
                &[],
            )
            .await;
        assert_eq!(tampered.status, 400);
        assert_eq!(tampered.json()["code"], "invalid_cursor");
        let changed = h
            .get_owner(
                &format!(
                    "/v0/cameras/{CAM_A}/stills?from=0&to={}&limit=1&cursor={cursor}",
                    100 * SEC
                ),
                &[],
            )
            .await;
        assert_eq!(changed.status, 400);
        assert_eq!(changed.json()["code"], "invalid_cursor");
    }

    #[tokio::test]
    async fn timed_still_by_time_serves_webp_immutable_cache_etag_304_and_handles_missing_or_away()
    {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        h.add_timed_still(CAM_A, 30 * SEC, 1920, 1080, b"webp-exact");

        let r = h
            .get_owner(&format!("/v0/cameras/{CAM_A}/stills/{}", 30 * SEC), &[])
            .await;
        assert_eq!(r.status, 200);
        assert_eq!(r.header("content-type"), Some("image/webp"));
        assert_eq!(
            r.header("cache-control"),
            Some("private, max-age=31536000, immutable")
        );
        assert_eq!(
            r.header("x-still-us"),
            Some((30 * SEC).to_string().as_str())
        );
        assert_eq!(r.body.as_ref(), b"webp-exact");
        let etag = r.header("etag").expect("etag").to_owned();

        let not_mod = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/stills/{}", 30 * SEC),
                &[("If-None-Match", etag.as_str())],
            )
            .await;
        assert_eq!(not_mod.status, 304);
        assert!(not_mod.body.is_empty());
        assert_eq!(
            not_mod.header("x-still-us"),
            Some((30 * SEC).to_string().as_str())
        );

        let missing = h
            .get_owner(&format!("/v0/cameras/{CAM_A}/stills/{}", 31 * SEC), &[])
            .await;
        assert_eq!(missing.status, 404);

        let bad_ts = h
            .get_owner(&format!("/v0/cameras/{CAM_A}/stills/not-a-time"), &[])
            .await;
        assert_eq!(bad_ts.status, 400);

        h.images_ready
            .store(false, std::sync::atomic::Ordering::Release);
        let away = h
            .get_owner(&format!("/v0/cameras/{CAM_A}/stills/{}", 30 * SEC), &[])
            .await;
        assert_eq!(away.status, 503);
    }

    #[tokio::test]
    async fn timed_still_nearest_uses_camera_cadence_and_sets_x_still_us_and_cache_headers() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        h.set_timed_stills_cadence(CAM_A, 10).await;
        h.add_timed_still(CAM_A, 30 * SEC, 1920, 1080, b"still-30");
        h.add_timed_still(CAM_A, 40 * SEC, 1920, 1080, b"still-40");

        // Exact hit: immutable cache + X-Still-Us.
        let exact = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/stills/nearest?t={}", 30 * SEC),
                &[],
            )
            .await;
        assert_eq!(exact.status, 200);
        assert_eq!(exact.body.as_ref(), b"still-30");
        assert_eq!(
            exact.header("x-still-us"),
            Some((30 * SEC).to_string().as_str())
        );
        assert_eq!(
            exact.header("cache-control"),
            Some("private, max-age=31536000, immutable")
        );

        // Within 10 s cadence (8 s after 40 s): 200 with private, no-cache and X-Still-Us = 40 s.
        let near = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/stills/nearest?t={}", 48 * SEC),
                &[],
            )
            .await;
        assert_eq!(near.status, 200);
        assert_eq!(near.body.as_ref(), b"still-40");
        assert_eq!(
            near.header("x-still-us"),
            Some((40 * SEC).to_string().as_str())
        );
        assert_eq!(near.header("cache-control"), Some("private, no-cache"));

        // Beyond 10 s cadence (12 s after 40 s): 404.
        let far = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/stills/nearest?t={}", 52 * SEC),
                &[],
            )
            .await;
        assert_eq!(far.status, 404);

        // Change cadence to 30 s: now 12 s away is within one cadence step!
        h.set_timed_stills_cadence(CAM_A, 30).await;
        let now_near = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/stills/nearest?t={}", 52 * SEC),
                &[],
            )
            .await;
        assert_eq!(now_near.status, 200);
        assert_eq!(now_near.body.as_ref(), b"still-40");
    }

    #[tokio::test]
    async fn timed_stills_endpoints_require_playback_grant() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        h.add_timed_still(CAM_A, 30 * SEC, 1920, 1080, b"still-30");

        let live_only = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_A),
                live: true,
                playback: false,
                sound: false,
                talk: false,
            }])
            .await;
        let playback = h
            .issue_viewer_token(vec![PutGrant {
                camera_id: id(CAM_A),
                live: false,
                playback: true,
                sound: false,
                talk: false,
            }])
            .await;

        let paths = [
            format!("/v0/cameras/{CAM_A}/stills?from=0&to={}", 100 * SEC),
            format!("/v0/cameras/{CAM_A}/stills/{}", 30 * SEC),
            format!("/v0/cameras/{CAM_A}/stills/nearest?t={}", 30 * SEC),
        ];
        for path in &paths {
            let denied = h.get_bearer(&live_only, path, &[]).await;
            assert_eq!(denied.status, 404, "live-only denied for {path}");
            let allowed = h.get_bearer(&playback, path, &[]).await;
            assert_eq!(allowed.status, 200, "playback allowed for {path}");
        }
        // Even malformed params must hide behind 404 for a caller without playback grant.
        let denied_bad = h
            .get_bearer(
                &live_only,
                &format!("/v0/cameras/{CAM_A}/stills/not-a-time"),
                &[],
            )
            .await;
        assert_eq!(denied_bad.status, 404);
    }

    #[tokio::test]
    async fn withdrawing_playback_during_held_read_answers_404_on_all_timed_still_routes() {
        let h = Arc::new(Harness::new(true).await);
        h.add_camera(CAM_A, "Front").await;
        h.add_timed_still(CAM_A, 30 * SEC, 1920, 1080, b"still-30");

        // Grab the exact ETag first so we also test the 304 path.
        let exact_ok = h
            .get_owner(&format!("/v0/cameras/{CAM_A}/stills/{}", 30 * SEC), &[])
            .await;
        assert_eq!(exact_ok.status, 200);
        let etag = exact_ok.header("etag").unwrap().to_owned();

        let cases = [
            (
                "list without next_cursor",
                format!(
                    "/v0/cameras/{CAM_A}/stills?from=0&to={}&limit=50",
                    100 * SEC
                ),
                vec![],
            ),
            (
                "exact 200",
                format!("/v0/cameras/{CAM_A}/stills/{}", 30 * SEC),
                vec![],
            ),
            (
                "exact 304",
                format!("/v0/cameras/{CAM_A}/stills/{}", 30 * SEC),
                vec![("If-None-Match", etag.clone())],
            ),
            (
                "nearest",
                format!("/v0/cameras/{CAM_A}/stills/nearest?t={}", 30 * SEC),
                vec![],
            ),
        ];

        for (label, path, req_headers) in cases {
            let (token, user, version) = h
                .issue_viewer(vec![PutGrant {
                    camera_id: id(CAM_A),
                    live: true,
                    playback: true,
                    sound: false,
                    talk: false,
                }])
                .await;

            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let entered_tx = Mutex::new(Some(entered_tx));
            let release_rx = Mutex::new(Some(release_rx));
            let store = h.store.clone();
            let timed_store = h.timed_store.clone();
            let ready = h.images_ready.clone();
            h.server.set_analysis(AnalysisRoutes {
                images_ready: Arc::new(move || ready.load(std::sync::atomic::Ordering::Acquire)),
                reader: Arc::new(move || store.lock().unwrap().reader()),
                timed_reader: Some(Arc::new(move || {
                    if let Some(tx) = entered_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = release_rx.lock().unwrap().take() {
                        let _ = rx.recv();
                    }
                    timed_store.lock().unwrap().reader()
                })),
                timezone: "Etc/UTC".to_owned(),
            });

            let h_req = h.clone();
            let token_req = token.clone();
            let path_req = path.clone();
            let task = tokio::spawn(async move {
                let hdrs: Vec<(&str, &str)> =
                    req_headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
                h_req.get_bearer(&token_req, &path_req, &hdrs).await
            });

            tokio::task::spawn_blocking(move || entered_rx.recv().unwrap())
                .await
                .unwrap();

            // Withdraw playback while keeping live access active.
            h.set_viewer_grants(
                &user,
                version,
                vec![PutGrant {
                    camera_id: id(CAM_A),
                    live: true,
                    playback: false,
                    sound: false,
                    talk: false,
                }],
            )
            .await;

            let _ = release_tx.send(());
            let reply = task.await.unwrap();
            assert_eq!(
                reply.status, 404,
                "{label}: withdrawn playback must return 404, got {}",
                reply.status
            );
            assert_eq!(reply.json()["code"], "not_found", "{label}");
        }
    }

    /// A second append for the same camera and timestamp while the pack is open must
    /// never replace the first committed image; both the exact URL and `nearest` keep the first
    /// image's bytes and ETag.
    #[tokio::test]
    async fn duplicate_timed_still_append_keeps_bytes_and_etag_on_exact_and_nearest() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let first_bytes = b"RIFF____WEBPVP8 first-timed-still-image".to_vec();
        let second_bytes = b"RIFF____WEBPVP8 second-different-payload-must-not-win".to_vec();
        h.add_timed_still(CAM_A, 30 * SEC, 1920, 1080, &first_bytes);

        let exact_before = h
            .get_owner(&format!("/v0/cameras/{CAM_A}/stills/{}", 30 * SEC), &[])
            .await;
        assert_eq!(exact_before.status, 200);
        assert_eq!(exact_before.body, first_bytes);
        let etag_exact_before = exact_before.header("etag").unwrap().to_owned();

        let nearest_before = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/stills/nearest?t={}", 30 * SEC),
                &[],
            )
            .await;
        assert_eq!(nearest_before.status, 200);
        assert_eq!(nearest_before.body, first_bytes);
        let etag_nearest_before = nearest_before.header("etag").unwrap().to_owned();

        // Second append at the same (camera, at_us) while the pack is still open.
        h.add_timed_still(CAM_A, 30 * SEC, 1280, 720, &second_bytes);

        let exact_after = h
            .get_owner(&format!("/v0/cameras/{CAM_A}/stills/{}", 30 * SEC), &[])
            .await;
        assert_eq!(exact_after.status, 200);
        assert_eq!(
            exact_after.body, first_bytes,
            "exact URL bytes changed after duplicate append"
        );
        assert_eq!(
            exact_after.header("etag").unwrap(),
            etag_exact_before,
            "exact URL ETag changed after duplicate append"
        );

        let nearest_after = h
            .get_owner(
                &format!("/v0/cameras/{CAM_A}/stills/nearest?t={}", 30 * SEC),
                &[],
            )
            .await;
        assert_eq!(nearest_after.status, 200);
        assert_eq!(
            nearest_after.body, first_bytes,
            "nearest URL bytes changed after duplicate append"
        );
        assert_eq!(
            nearest_after.header("etag").unwrap(),
            etag_nearest_before,
            "nearest URL ETag changed after duplicate append"
        );
    }

    /// All three timed-still routes answer 400 `malformed` for an authorized
    /// malformed request and 404 `not_found` without the playback grant.
    #[tokio::test]
    async fn malformed_timed_still_inputs_answer_400_authorized_and_404_without_grant() {
        let h = Harness::new(true).await;
        h.add_camera(CAM_A, "Front").await;
        let (live_only, _, _) = h
            .issue_viewer(vec![PutGrant {
                camera_id: id(CAM_A),
                live: true,
                playback: false,
                sound: false,
                talk: false,
            }])
            .await;

        for path in [
            format!("/v0/cameras/{CAM_A}/stills?from=not-a-time&to=10"),
            format!("/v0/cameras/{CAM_A}/stills/not-a-time"),
            format!("/v0/cameras/{CAM_A}/stills/nearest?t=not-a-time"),
        ] {
            let auth = h.get_owner(&path, &[]).await;
            assert_eq!(auth.status, 400, "authorized {path}");
            assert_eq!(auth.json()["code"], "malformed", "authorized {path}");

            let denied = h.get_bearer(&live_only, &path, &[]).await;
            assert_eq!(denied.status, 404, "without playback grant {path}");
            assert_eq!(denied.json()["code"], "not_found", "without grant {path}");
        }
    }
}
