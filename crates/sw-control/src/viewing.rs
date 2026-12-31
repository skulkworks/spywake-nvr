//! Viewing (`/viewing`) and the camera order (`/camera-order` and the projected `camera_order` mirror item).
//!
//! Viewing is one item keyed by the installation ID, seeded at open and read by every principal.
//!
//! The camera order is stored once, as the item `camera_order` keyed by the installation ID, holding every configured
//! camera's ID. That stored item is never sent as it is: every read (GET, a snapshot, a mirror event) sends the
//! caller's projection, the stored list filtered to the cameras the caller's catalog shows, with a version that is a
//! hash of the list sent ([`order_version`]). A change among cameras the caller can't see so gives the same item and
//! version.
//!
//! Each journalled change to the stored order carries the list before it (`_before`) beside the list after it. A
//! socket sends a principal a `camera_order` change only when the change moved that principal's projection, and then
//! sends the current projection, read when it sends: the item is state, not history.
use super::*;
use crate::items::Condition;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use sw_api::{CameraOrder, Item, PutCameraOrder, PutViewing, Role, TimeFormat, Viewing};

/// The kind of the Viewing item.
pub(crate) const VIEWING: &str = "viewing";
/// The kind of the stored and projected camera order.
pub(crate) const ORDER: &str = "camera_order";

/// The version of a camera order list as one principal receives it: the first eight bytes of SHA-256 over a domain
/// tag and the IDs, reduced to 1 to 2^53 − 1 so it is a valid version on every client. It depends only on the list
/// sent, so it is the same for every principal that receives the same list.
pub(crate) fn order_version(ids: &[Id]) -> u64 {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"sw.camera_order.v1");
    for id in ids {
        hash.update(b"\n");
        hash.update(id.as_str().as_bytes());
    }
    let digest = hash.finalize();
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(first) % (sw_api::MAX_EXACT as u64) + 1
}

/// The order a list asks for, made canonical: IDs of cameras that aren't configured and repeats dropped, then every
/// configured camera the list leaves out, in the order `current` has them, then any still missing, by ID.
pub(crate) fn canonical(asked: &[Id], current: &[Id], live: &BTreeSet<Id>) -> Vec<Id> {
    let mut seen = BTreeSet::new();
    let mut result = Vec::with_capacity(live.len());
    for id in asked.iter().chain(current).chain(live) {
        if live.contains(id) && seen.insert(id.clone()) {
            result.push(id.clone());
        }
    }
    result
}

/// Seed Viewing and the camera order where they are missing, inside `Control::open`'s transaction; the changes are
/// journalled by the caller. The first order (on upgrade, or empty on a new installation) sorts the cameras by name
/// folded to lower case and compared by code point, then by ID.
pub(crate) fn seed(
    tx: &rusqlite::Transaction<'_>,
    installation: &str,
    changes: &mut Vec<Value>,
) -> Result<()> {
    let viewing = serde_json::to_value(Viewing::default())?;
    if tx.execute(
        "INSERT OR IGNORE INTO control_items(kind,id,version,value) VALUES(?,?,1,?)",
        params![VIEWING, installation, serde_json::to_string(&viewing)?],
    )? > 0
    {
        changes.push(json!({"op":"upsert","entry":{"id":installation,"version":1,"resource":{"kind":VIEWING,"data":viewing}}}));
    }
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM control_items WHERE kind=? AND id=?)",
        params![ORDER, installation],
        |r| r.get(0),
    )?;
    if !exists {
        let mut cameras: Vec<(String, String)> = {
            let mut q = tx.prepare(
                "SELECT id,coalesce(json_extract(value,'$.name'),'') FROM control_items \
                 WHERE kind='camera' AND value IS NOT NULL",
            )?;
            q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        // Strings compare by their UTF-8 bytes, which is code point order.
        cameras.sort_by_cached_key(|(id, name)| (name.to_lowercase(), id.clone()));
        let order =
            json!({"camera_ids": cameras.into_iter().map(|(id, _)| id).collect::<Vec<_>>()});
        tx.execute(
            "INSERT INTO control_items(kind,id,version,value) VALUES(?,?,1,?)",
            params![ORDER, installation, serde_json::to_string(&order)?],
        )?;
        // Journalled as the item's creation, with no list before it, so every mirror resuming from before it
        // receives its projection, even an empty one.
        changes.push(json!({"op":"upsert","entry":{"id":installation,"version":1,"resource":{"kind":ORDER,"data":order}}}));
    }
    Ok(())
}

impl Control {
    /// How the server's own text writes a time of day: Viewing's time format, 24-hour where the stored item has none.
    pub fn time_format(&self) -> Result<TimeFormat> {
        let stored: Option<Option<String>> = self
            .db
            .query_row(
                "SELECT json_extract(value,'$.time_format') FROM control_items WHERE kind=? AND value IS NOT NULL",
                [VIEWING],
                |r| r.get(0),
            )
            .optional()?;
        match stored.flatten() {
            Some(format) => Ok(serde_json::from_value(Value::String(format))?),
            None => Ok(TimeFormat::default()),
        }
    }
}

impl Authorized<'_> {
    /// Omit the admin-only defaults from the Viewing item sent to viewers.
    pub(crate) fn project_viewing(&self, data: &mut Value) {
        if !matches!(self.session.role, Role::Admin)
            && let Some(viewing) = data.as_object_mut()
        {
            viewing.remove("default_text_overlays");
        }
    }

    /// GET /viewing: every principal.
    pub fn viewing(&self) -> Result<Item<Viewing>> {
        let (version, text): (i64, String) = self
            .tx
            .query_row(
                "SELECT version,value FROM control_items WHERE kind=? AND id=? AND value IS NOT NULL",
                params![VIEWING, self.installation.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or(Error::Unavailable)?;
        let mut data = serde_json::from_str(&text)?;
        self.project_viewing(&mut data);
        Ok(Item {
            id: self.installation.clone(),
            version: (version as u64).try_into()?,
            value: serde_json::from_value(data)?,
        })
    }

    /// Parses an HTTP write, reporting invalid text fields by name.
    pub fn put_viewing_json(
        &mut self,
        condition: Condition,
        input: Value,
    ) -> Result<Item<Viewing>> {
        self.admin()?;
        super::text_overlays::check_viewing_input(&input)?;
        self.put_viewing(
            condition,
            serde_json::from_value(input).map_err(|_| Error::Rule("malformed"))?,
        )
    }

    /// PUT /viewing: admin only, with If-Match of the current version. Moves the configuration ETag.
    pub fn put_viewing(
        &mut self,
        condition: Condition,
        viewing: PutViewing,
    ) -> Result<Item<Viewing>> {
        self.admin()?;
        let version = self.check(VIEWING, self.installation, condition)?;
        let current = self.viewing()?;
        let next = super::text_overlays::viewing(viewing, &current.value)?;
        if next == current.value {
            return Ok(current);
        }
        if next.default_text_overlays != current.value.default_text_overlays {
            self.refresh_text_catalog(&next)?;
        }
        let item = self.save(VIEWING, self.installation, version, next)?;
        self.bump_config()?;
        Ok(item)
    }

    /// The configured cameras' IDs.
    fn live_cameras(&self) -> Result<BTreeSet<Id>> {
        let mut q = self
            .tx
            .prepare("SELECT id FROM control_items WHERE kind='camera' AND value IS NOT NULL")?;
        let rows = q.query_map([], |r| r.get::<_, String>(0))?;
        rows.map(|r| Ok(r?.try_into()?)).collect()
    }

    /// The stored order as it is, and its row version.
    fn stored_order(&self) -> Result<(Vec<Id>, Option<u64>)> {
        let row: Option<(i64, String)> = self
            .tx
            .query_row(
                "SELECT version,value FROM control_items WHERE kind=? AND id=? AND value IS NOT NULL",
                params![ORDER, self.installation.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            Some((version, text)) => {
                let order: CameraOrder = serde_json::from_str(&text)?;
                Ok((order.camera_ids, Some(version as u64)))
            }
            None => Ok((vec![], None)),
        }
    }

    /// Every configured camera, in the server's order.
    pub(crate) fn full_order(&self) -> Result<Vec<Id>> {
        let (stored, _) = self.stored_order()?;
        Ok(canonical(&stored, &[], &self.live_cameras()?))
    }

    /// Whether this principal's catalog shows `camera`, given that it is configured: admin, or either grant.
    fn sees(&self, camera: &str) -> bool {
        matches!(self.session.role, Role::Admin)
            || self
                .session
                .grants
                .iter()
                .any(|g| g.camera_id.as_str() == camera && (g.live || g.playback))
    }

    /// This principal's projection of the order: the configured cameras its catalog shows, in the server's order.
    fn projected_order(&self) -> Result<Vec<Id>> {
        let mut order = self.full_order()?;
        order.retain(|id| self.sees(id.as_str()));
        Ok(order)
    }

    /// GET /camera-order: an admin's answers the whole order; every other principal's answers its projection. The
    /// version is [`order_version`] of the list answered.
    pub fn camera_order(&self) -> Result<Item<CameraOrder>> {
        let camera_ids = self.projected_order()?;
        Ok(Item {
            id: self.installation.clone(),
            version: order_version(&camera_ids).try_into()?,
            value: CameraOrder { camera_ids },
        })
    }

    /// The `camera_order` mirror entry for this principal, as a snapshot item or an upsert's entry.
    pub(crate) fn order_entry(&self) -> Result<Value> {
        let item = self.camera_order()?;
        Ok(json!({"id":item.id,"version":item.version,"resource":{"kind":ORDER,"data":item.value}}))
    }

    /// Whether a journalled `camera_order` change moved this principal's projection: its list before and after,
    /// each filtered to the cameras this principal's catalog shows, differ. The item's creation (the upgrade seed,
    /// journalled with no list before it) reaches everyone.
    pub(crate) fn order_change_visible(&self, change: &Value) -> bool {
        if change.get("_before").is_none_or(Value::is_null) {
            return true;
        }
        let project = |list: &Value| -> Vec<String> {
            list.as_array()
                .map(|ids| {
                    ids.iter()
                        .filter_map(Value::as_str)
                        .filter(|id| self.sees(id))
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        project(&change["_before"]) != project(&change["entry"]["resource"]["data"]["camera_ids"])
    }

    /// PUT /camera-order: admin only, with If-Match of the whole order's version. Answers the canonical order; an
    /// order that is already the server's changes nothing.
    pub fn put_camera_order(
        &mut self,
        condition: Condition,
        order: PutCameraOrder,
    ) -> Result<Item<CameraOrder>> {
        self.admin()?;
        let current = self.full_order()?;
        let version = order_version(&current);
        if !matches!(condition, Condition::Match(v) if v == version) {
            return Err(Error::Stale(Some(version)));
        }
        let next = canonical(&order.camera_ids, &current, &self.live_cameras()?);
        if next != current {
            self.store_order(next)?;
            self.bump_config()?;
        }
        self.camera_order()
    }

    /// A schema 2 import's order, made canonical against the cameras configured once the import's cameras are in.
    pub(crate) fn import_order(&self, asked: &[Id]) -> Result<()> {
        let current = self.full_order()?;
        let next = canonical(asked, &current, &self.live_cameras()?);
        if next != self.stored_order()?.0 {
            self.store_order(next)?;
        }
        Ok(())
    }

    /// Bring the stored order in line with the configured cameras after a camera is created (appended) or removed
    /// (dropped). Any other camera write leaves the order as it is.
    pub(crate) fn sync_order(&self) -> Result<()> {
        let (stored, _) = self.stored_order()?;
        let next = canonical(&stored, &[], &self.live_cameras()?);
        if next != stored {
            self.store_order(next)?;
        }
        Ok(())
    }

    /// Save the stored order and journal it with the list before it. Several changes in one transaction become one
    /// journalled change, with the list from before the first.
    fn store_order(&self, next: Vec<Id>) -> Result<()> {
        let (before, version) = self.stored_order()?;
        let version = version
            .unwrap_or(0)
            .checked_add(1)
            .filter(|v| *v <= sw_api::MAX_EXACT as u64)
            .ok_or(Error::Unavailable)?;
        let data = serde_json::to_value(CameraOrder { camera_ids: next })?;
        self.tx.execute(
            "INSERT INTO control_items VALUES(?,?,?,?) ON CONFLICT(kind,id) DO UPDATE SET version=excluded.version,value=excluded.value",
            params![ORDER, self.installation.as_str(), version as i64, serde_json::to_string(&data)?],
        )?;
        let mut changes = self.changes.borrow_mut();
        let earlier = changes
            .iter()
            .position(|c| c["op"] == "upsert" && c["entry"]["resource"]["kind"] == ORDER);
        let before = match earlier {
            Some(at) => changes.remove(at)["_before"].take(),
            None => serde_json::to_value(before)?,
        };
        changes.push(json!({"op":"upsert","entry":{"id":self.installation,"version":version,"resource":{"kind":ORDER,"data":data}},"_before":before}));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> Id {
        format!("00000000-0000-4000-8000-0000000000{n:02x}")
            .try_into()
            .unwrap()
    }

    #[test]
    fn canonical_drops_unknown_and_repeats_and_appends_missing_in_current_order() {
        let live: BTreeSet<Id> = [id(1), id(2), id(3), id(4)].into();
        let current = vec![id(4), id(3), id(2), id(1)];
        let asked = vec![id(2), id(9), id(2), id(1)];
        assert_eq!(
            canonical(&asked, &current, &live),
            vec![id(2), id(1), id(4), id(3)]
        );
        assert_eq!(canonical(&[], &[], &live), vec![id(1), id(2), id(3), id(4)]);
    }

    #[test]
    fn order_version_depends_only_on_the_list_and_is_a_valid_version() {
        let a = order_version(&[id(1), id(2)]);
        assert_eq!(a, order_version(&[id(1), id(2)]));
        assert_ne!(a, order_version(&[id(2), id(1)]));
        assert_ne!(order_version(&[]), order_version(&[id(1)]));
        for list in [vec![], vec![id(1)], vec![id(1), id(2)]] {
            let v = order_version(&list);
            assert!((1..=sw_api::MAX_EXACT as u64).contains(&v));
        }
    }
}
