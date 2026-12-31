//! Slots by instance, purpose and connection number. The generation guard prevents a retired writer from releasing its successor.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};
use sw_api::{Id, MediaPurpose};
use sw_control::{Error, Result};
use tokio::sync::watch;

/// Credential, instance, whether it is for recordings, and the number of the connection within these.
type Key = (Id, Id, bool, u8);
/// Live media sockets the installation holds open. A replacement for an admitted slot is never refused.
pub(crate) const LIVE_TOTAL: usize = 64;
/// Active media instances one credential may hold, as /info advertises it.
pub(crate) const INSTANCES_PER_CREDENTIAL: u16 = 4;
#[derive(Clone, Default)]
pub(crate) struct Registry(Arc<Mutex<BTreeMap<Key, watch::Sender<bool>>>>);

pub(super) struct Lease {
    registry: Registry,
    key: Key,
    pub cancelled: watch::Receiver<bool>,
}
/// The close code and reason a media upgrade at its credential's cap of instances is answered with (api.md, Media
/// session): an HTTP 429 at the upgrade is hidden from a browser, which sees only a failed socket.
pub(crate) const CAP_CLOSE_CODE: u16 = 4429;
pub(crate) const CAP_CLOSE_REASON: &str = "media_instances_per_credential";
/// Whether a new instance of this credential would pass its cap: the instance is not one it holds, and it holds four.
fn credential_full(slots: &BTreeMap<Key, watch::Sender<bool>>, key: &Key) -> bool {
    if slots.contains_key(key) {
        return false;
    }
    let instances: BTreeSet<_> = slots
        .keys()
        .filter(|k| k.0 == key.0)
        .map(|k| &k.1)
        .collect();
    !instances.contains(&key.1) && instances.len() >= usize::from(INSTANCES_PER_CREDENTIAL)
}
/// Why an upgrade gets no slot: its credential holds as many instances as it may (the client is told so on an open
/// socket, 4429), or the installation holds as many sockets of the purpose as it may (HTTP 429 rate_limited).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoRoom {
    Credential,
    Installation,
}
impl From<NoRoom> for Error {
    fn from(_: NoRoom) -> Self {
        Error::Rule("rate_limited")
    }
}
fn room(slots: &BTreeMap<Key, watch::Sender<bool>>, key: &Key) -> std::result::Result<(), NoRoom> {
    if slots.contains_key(key) {
        return Ok(());
    }
    if credential_full(slots, key) {
        return Err(NoRoom::Credential);
    }
    if slots.keys().filter(|k| k.2 == key.2).count() >= if key.2 { 16 } else { LIVE_TOTAL } {
        return Err(NoRoom::Installation);
    }
    Ok(())
}
impl Registry {
    /// Refuse an upgrade that [`Registry::admit`] would refuse, saying which cap refused it, without taking or
    /// replacing a slot, so nothing is opened for a client at its cap and a failed upgrade never displaces the socket
    /// it would have replaced. The outer error is a registry that cannot be read.
    pub(super) fn has_room(
        &self,
        principal: &Id,
        instance: &Id,
        purpose: MediaPurpose,
        number: u8,
    ) -> Result<std::result::Result<(), NoRoom>> {
        let key = (
            principal.clone(),
            instance.clone(),
            purpose == MediaPurpose::Archive,
            number,
        );
        Ok(room(&*self.0.lock().map_err(|_| Error::Unavailable)?, &key))
    }
    /// Take the slot, or say which cap refused it: the final, locked check, which another upgrade can lose to after
    /// [`Registry::has_room`] said yes, so the refusal keeps its meaning to the end.
    pub(super) fn admit(
        &self,
        principal: Id,
        instance: Id,
        purpose: MediaPurpose,
        number: u8,
    ) -> Result<std::result::Result<Lease, NoRoom>> {
        let archive = purpose == MediaPurpose::Archive;
        let key = (principal, instance, archive, number);
        let mut slots = self.0.lock().map_err(|_| Error::Unavailable)?;
        if let Err(refused) = room(&slots, &key) {
            return Ok(Err(refused));
        }
        let (stop, cancelled) = watch::channel(false);
        if let Some(old) = slots.insert(key.clone(), stop) {
            old.send_replace(true);
        }
        Ok(Ok(Lease {
            registry: self.clone(),
            key,
            cancelled,
        }))
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        let mut slots = self.registry.0.lock().unwrap_or_else(|e| e.into_inner());
        if slots
            .get(&self.key)
            .is_some_and(|s| s.subscribe().same_channel(&self.cancelled))
        {
            slots.remove(&self.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_connections_of_one_instance_count_as_one_and_replace_only_their_own_number() {
        let id = |n: u8| -> Id {
            serde_json::from_value(format!("00000000-0000-4000-8000-0000000000{n:02}").into())
                .unwrap()
        };
        let slots = Registry::default();
        let live = |instance, number| {
            slots
                .admit(id(0), id(instance), MediaPurpose::Live, number)
                .unwrap()
        };
        let window: Vec<_> = (1..=3).map(|n| live(1, n).ok().unwrap()).collect();
        // The other three instances still fit, and the fifth still doesn't.
        let _others: Vec<_> = (2..=4).map(|n| live(n, 1).ok().unwrap()).collect();
        assert_eq!(live(5, 1).err(), Some(NoRoom::Credential));
        // The second connection comes back: only the one it replaces is told to stop.
        let _back = live(1, 2).ok().unwrap();
        assert_eq!(
            window
                .iter()
                .map(|w| *w.cancelled.borrow())
                .collect::<Vec<_>>(),
            [false, true, false]
        );
        // The replaced one's end leaves its successor the slot, and the instance goes with its last connection.
        drop(window);
        assert_eq!(live(5, 1).err(), Some(NoRoom::Credential));
        drop(_back);
        assert!(live(5, 1).is_ok());
    }
}
