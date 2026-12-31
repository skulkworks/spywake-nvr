//! Incident notices: the names they carry. Delivery is in `crate::notify`.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::RwLock;
use sw_analysis::outputs::NoticeNames;
use sw_geom::ClassCode;
use uuid::Uuid;

/// Camera and zone names from the configuration, replaced whole at each configuration change; class names from the
/// built-in class table. Read on the writer thread: a read takes the lock for a map lookup, and the server holds it
/// only to swap in new maps.
#[derive(Default)]
pub struct Names {
    maps: RwLock<Maps>,
    classes: BTreeMap<ClassCode, String>,
}

#[derive(Default)]
struct Maps {
    cameras: BTreeMap<String, String>,
    zones: BTreeMap<(String, Uuid), String>,
    /// The cameras whose motion incidents notify (their effective `motion_notifies`).
    motion_notifies: BTreeSet<String>,
}

impl Names {
    /// Names with the built-in class table and no cameras yet.
    pub fn new() -> Names {
        Names {
            maps: RwLock::default(),
            classes: sw_geom::builtin_classes()
                .into_iter()
                .map(|c| (c.code, c.name))
                .collect(),
        }
    }

    /// Replaces the camera names (by camera id) and the zone names (by camera id and zone id).
    pub fn set(&self, cameras: BTreeMap<String, String>, zones: BTreeMap<(String, Uuid), String>) {
        let mut maps = self.maps.write().unwrap_or_else(|e| e.into_inner());
        maps.cameras = cameras;
        maps.zones = zones;
    }

    /// Replaces the cameras whose motion incidents notify.
    pub fn set_motion_notifies(&self, cameras: BTreeSet<String>) {
        self.maps
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .motion_notifies = cameras;
    }
}

impl NoticeNames for Names {
    fn camera(&self, camera_id: &str) -> String {
        let maps = self.maps.read().unwrap_or_else(|e| e.into_inner());
        maps.cameras
            .get(camera_id)
            .cloned()
            .unwrap_or_else(|| camera_id.to_owned())
    }

    fn class(&self, code: ClassCode) -> String {
        self.classes
            .get(&code)
            .cloned()
            .unwrap_or_else(|| code.to_string())
    }

    fn zone(&self, camera_id: &str, zone: Uuid) -> String {
        let maps = self.maps.read().unwrap_or_else(|e| e.into_inner());
        maps.zones
            .get(&(camera_id.to_owned(), zone))
            .cloned()
            .unwrap_or_else(|| zone.to_string())
    }

    fn motion_notifies(&self, camera_id: &str) -> bool {
        let maps = self.maps.read().unwrap_or_else(|e| e.into_inner());
        maps.motion_notifies.contains(camera_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cover_builtin_classes_from_sw_geom() {
        let names = Names::new();
        for entry in sw_geom::builtin_classes() {
            assert_eq!(names.class(entry.code), entry.name);
        }
        assert_eq!(names.class(303), "dog");
        assert_eq!(names.class(999), "999");
    }

    #[test]
    fn motion_notifies_only_for_the_cameras_set() {
        let names = Names::new();
        assert!(!names.motion_notifies("cam-a"), "off until set");
        names.set_motion_notifies(BTreeSet::from(["cam-a".to_owned()]));
        assert!(names.motion_notifies("cam-a"));
        assert!(!names.motion_notifies("cam-b"));
        // Names replaced at a configuration change leave the motion set as it was.
        names.set(BTreeMap::new(), BTreeMap::new());
        assert!(names.motion_notifies("cam-a"));
        names.set_motion_notifies(BTreeSet::new());
        assert!(!names.motion_notifies("cam-a"));
    }
}
