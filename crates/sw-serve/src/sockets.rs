//! Open event socket counts (media sockets are counted by their admission registry), charged when a socket opens and released when it closes.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use sw_api::Id;
use sw_control::{Error, Result};

/// Event sockets one principal may hold open.
pub(crate) const EVENTS_PER_PRINCIPAL: usize = 16;
/// Event sockets the installation holds open.
pub(crate) const EVENTS_TOTAL: usize = 128;
/// Talk sockets one principal may hold open: one for each page or window.
pub(crate) const TALK_PER_PRINCIPAL: usize = 4;
/// Talk sockets the installation holds open.
pub(crate) const TALK_TOTAL: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    Events,
    Talk,
}

#[derive(Default)]
struct Counts {
    open: BTreeMap<(Kind, Id), usize>,
    total: BTreeMap<Kind, usize>,
}

/// Socket counts per principal and kind.
#[derive(Clone, Default)]
pub(crate) struct Sockets(Arc<Mutex<Counts>>);

/// One counted socket, released on drop.
pub(crate) struct Slot {
    sockets: Sockets,
    key: (Kind, Id),
}

impl Sockets {
    /// Count a new socket or refuse it with rate_limited. Sockets already open are never affected.
    pub(crate) fn open(&self, kind: Kind, principal: Id) -> Result<Slot> {
        let (per_principal, total) = match kind {
            Kind::Events => (EVENTS_PER_PRINCIPAL, EVENTS_TOTAL),
            Kind::Talk => (TALK_PER_PRINCIPAL, TALK_TOTAL),
        };
        let mut c = self.0.lock().map_err(|_| Error::Unavailable)?;
        let key = (kind, principal);
        if c.open.get(&key).copied().unwrap_or(0) >= per_principal
            || c.total.get(&kind).copied().unwrap_or(0) >= total
        {
            return Err(Error::Rule("rate_limited"));
        }
        *c.open.entry(key.clone()).or_default() += 1;
        *c.total.entry(kind).or_default() += 1;
        Ok(Slot {
            sockets: self.clone(),
            key,
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut c = self.sockets.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = c.open.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                c.open.remove(&self.key);
            }
        }
        if let Some(n) = c.total.get_mut(&self.key.0) {
            *n = n.saturating_sub(1);
        }
    }
}
