/// Numeric object class identifier.
pub type ClassCode = u16;

/// Unclassified object.
pub const UNKNOWN: ClassCode = 0;

/// Person top-level class.
pub const PERSON: ClassCode = 1;

/// Vehicle top-level class.
pub const VEHICLE: ClassCode = 2;

/// Animal top-level class.
pub const ANIMAL: ClassCode = 3;

/// A person riding a bicycle, a kind of [`PERSON`]. No detector gives it: the tracker's rider rule makes it of a person
/// and the [`BICYCLE`] under them.
pub const CYCLIST: ClassCode = 101;

/// A person riding a motorcycle, a kind of [`PERSON`], made like [`CYCLIST`] of a person and a [`MOTORCYCLE`].
pub const MOTORCYCLIST: ClassCode = 102;

/// A bicycle, a kind of [`VEHICLE`].
pub const BICYCLE: ClassCode = 202;

/// A motorcycle, a kind of [`VEHICLE`].
pub const MOTORCYCLE: ClassCode = 203;

/// One entry in the installation-wide Spywake class table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassEntry {
    /// Numeric class code.
    pub code: ClassCode,
    /// Human-readable lowercase class name.
    pub name: String,
    /// Optional parent class code for species and subtypes.
    pub parent: Option<ClassCode>,
}

const BUILTIN_TABLE: [(ClassCode, &str, Option<ClassCode>); 19] = [
    (UNKNOWN, "unknown", None),
    (PERSON, "person", None),
    (VEHICLE, "vehicle", None),
    (ANIMAL, "animal", None),
    (CYCLIST, "cyclist", Some(PERSON)),
    (MOTORCYCLIST, "motorcyclist", Some(PERSON)),
    (201, "car", Some(VEHICLE)),
    (BICYCLE, "bicycle", Some(VEHICLE)),
    (MOTORCYCLE, "motorcycle", Some(VEHICLE)),
    (204, "bus", Some(VEHICLE)),
    (205, "truck", Some(VEHICLE)),
    (301, "bird", Some(ANIMAL)),
    (302, "cat", Some(ANIMAL)),
    (303, "dog", Some(ANIMAL)),
    (304, "bear", Some(ANIMAL)),
    (305, "deer", Some(ANIMAL)),
    (306, "mountain lion", Some(ANIMAL)),
    (307, "bobcat", Some(ANIMAL)),
    (308, "coyote", Some(ANIMAL)),
];

/// Returns the built-in class table, in ascending code order.
pub fn builtin_classes() -> Vec<ClassEntry> {
    BUILTIN_TABLE
        .iter()
        .map(|&(code, name, parent)| ClassEntry {
            code,
            name: name.to_string(),
            parent,
        })
        .collect()
}

/// Returns whether `code` is present in [`builtin_classes`].
pub fn is_builtin_class(code: ClassCode) -> bool {
    BUILTIN_TABLE.iter().any(|&(c, _, _)| c == code)
}

/// Returns the parent class code for `code`.
///
/// Codes below 100 are returned unchanged. Codes 100 and above encode `parent * 100 + n`,
/// so this divides once by 100 (`code / 100`), including codes 10000 and above.
pub fn parent(code: ClassCode) -> ClassCode {
    if code >= 100 { code / 100 } else { code }
}

/// The class of a person riding a two-wheeler of class `code`: [`CYCLIST`] for a [`BICYCLE`], [`MOTORCYCLIST`] for a
/// [`MOTORCYCLE`], and `None` for every other code. A plain [`VEHICLE`], all that a class map from before vehicles had
/// kinds gives, is not known to be a two-wheeler.
pub fn rider_of(code: ClassCode) -> Option<ClassCode> {
    match code {
        BICYCLE => Some(CYCLIST),
        MOTORCYCLE => Some(MOTORCYCLIST),
        _ => None,
    }
}

/// Whether `code` is a rider's class ([`CYCLIST`] or [`MOTORCYCLIST`]).
pub fn is_rider(code: ClassCode) -> bool {
    matches!(code, CYCLIST | MOTORCYCLIST)
}

/// The top-level classes a detection of class `code` counts under: its [`parent`], and for a rider ([`CYCLIST`] or
/// [`MOTORCYCLIST`]) [`VEHICLE`] as well, since someone riding is both a person and a vehicle on the road. No class is
/// given twice.
pub fn counted_under(code: ClassCode) -> impl Iterator<Item = ClassCode> {
    std::iter::once(parent(code)).chain(is_rider(code).then_some(VEHICLE))
}

/// Whether a list of classes `listed` covers a detection of class `code`.
///
/// A list covers a class it holds, and every kind of a top-level class it holds, by [`counted_under`]: [`VEHICLE`]
/// covers every kind of vehicle and riders, and [`PERSON`] covers riders too. Alert rules, zones and incident filters
/// all use this. Recording lists have a rule of their own (`RecordClasses` in `sw-incident`).
pub fn list_covers_class(listed: &[ClassCode], code: ClassCode) -> bool {
    listed.contains(&code) || counted_under(code).any(|top| listed.contains(&top))
}

/// Whether `code` is a kind of animal (dog, bird) and not plain [`ANIMAL`].
pub fn is_species(code: ClassCode) -> bool {
    code != ANIMAL && parent(code) == ANIMAL
}

/// Returns whether `a` and `b` share the same [`parent`] class code.
///
/// Compares `parent(a) == parent(b)` for all codes, including [`UNKNOWN`].
pub fn same_parent(a: ClassCode, b: ClassCode) -> bool {
    parent(a) == parent(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn riders_count_under_people_and_vehicles() {
        let under = |code| counted_under(code).collect::<Vec<_>>();
        assert_eq!(under(CYCLIST), [PERSON, VEHICLE]);
        assert_eq!(under(MOTORCYCLIST), [PERSON, VEHICLE]);
        assert_eq!(under(PERSON), [PERSON]);
        assert_eq!(under(BICYCLE), [VEHICLE]);
        assert_eq!(under(VEHICLE), [VEHICLE]);
        assert_eq!(under(303), [ANIMAL]);
    }

    #[test]
    fn a_list_covers_riders_under_people_and_vehicles() {
        for rider in [CYCLIST, MOTORCYCLIST] {
            assert!(list_covers_class(&[VEHICLE], rider));
            assert!(list_covers_class(&[PERSON], rider));
            assert!(list_covers_class(&[rider], rider));
            for vehicle in [201, BICYCLE, MOTORCYCLE, 204, 205] {
                assert!(!list_covers_class(&[vehicle], rider), "{vehicle}, {rider}");
            }
            assert!(!list_covers_class(&[ANIMAL], rider));
        }
        assert!(!list_covers_class(&[VEHICLE], PERSON));
        assert!(list_covers_class(&[VEHICLE], 201));
        assert!(list_covers_class(&[201], 201));
        assert!(!list_covers_class(&[VEHICLE], 301));
    }

    #[test]
    fn parent_codes() {
        assert_eq!(parent(1), 1);
        assert_eq!(parent(3), 3);
        assert_eq!(parent(301), 3);
        assert_eq!(parent(308), 3);

        assert!(same_parent(301, 3));
        assert!(same_parent(302, 303));
        assert!(!same_parent(301, 1));
    }

    #[test]
    fn builtin_table_entries_and_order() {
        let table = builtin_classes();
        let expected = vec![
            ClassEntry {
                code: UNKNOWN,
                name: "unknown".to_string(),
                parent: None,
            },
            ClassEntry {
                code: PERSON,
                name: "person".to_string(),
                parent: None,
            },
            ClassEntry {
                code: VEHICLE,
                name: "vehicle".to_string(),
                parent: None,
            },
            ClassEntry {
                code: ANIMAL,
                name: "animal".to_string(),
                parent: None,
            },
            ClassEntry {
                code: 101,
                name: "cyclist".to_string(),
                parent: Some(PERSON),
            },
            ClassEntry {
                code: 102,
                name: "motorcyclist".to_string(),
                parent: Some(PERSON),
            },
            ClassEntry {
                code: 201,
                name: "car".to_string(),
                parent: Some(VEHICLE),
            },
            ClassEntry {
                code: 202,
                name: "bicycle".to_string(),
                parent: Some(VEHICLE),
            },
            ClassEntry {
                code: 203,
                name: "motorcycle".to_string(),
                parent: Some(VEHICLE),
            },
            ClassEntry {
                code: 204,
                name: "bus".to_string(),
                parent: Some(VEHICLE),
            },
            ClassEntry {
                code: 205,
                name: "truck".to_string(),
                parent: Some(VEHICLE),
            },
            ClassEntry {
                code: 301,
                name: "bird".to_string(),
                parent: Some(ANIMAL),
            },
            ClassEntry {
                code: 302,
                name: "cat".to_string(),
                parent: Some(ANIMAL),
            },
            ClassEntry {
                code: 303,
                name: "dog".to_string(),
                parent: Some(ANIMAL),
            },
            ClassEntry {
                code: 304,
                name: "bear".to_string(),
                parent: Some(ANIMAL),
            },
            ClassEntry {
                code: 305,
                name: "deer".to_string(),
                parent: Some(ANIMAL),
            },
            ClassEntry {
                code: 306,
                name: "mountain lion".to_string(),
                parent: Some(ANIMAL),
            },
            ClassEntry {
                code: 307,
                name: "bobcat".to_string(),
                parent: Some(ANIMAL),
            },
            ClassEntry {
                code: 308,
                name: "coyote".to_string(),
                parent: Some(ANIMAL),
            },
        ];
        assert_eq!(table, expected);
        assert!(table.windows(2).all(|w| w[0].code < w[1].code));
        for entry in &table {
            assert!(is_builtin_class(entry.code));
            match entry.parent {
                None => assert_eq!(parent(entry.code), entry.code),
                Some(p) => assert_eq!(parent(entry.code), p),
            }
        }
        assert!(!is_builtin_class(4));
        for no_kind in [100, 200, 300] {
            assert!(!is_builtin_class(no_kind));
        }
        assert!(!is_builtin_class(309));
    }

    #[test]
    fn riders_are_people_on_bicycles_and_motorcycles() {
        assert_eq!(rider_of(BICYCLE), Some(CYCLIST));
        assert_eq!(rider_of(MOTORCYCLE), Some(MOTORCYCLIST));
        for other in [UNKNOWN, PERSON, VEHICLE, ANIMAL, CYCLIST, 201, 204, 205] {
            assert_eq!(rider_of(other), None, "{other}");
        }
        for rider in [CYCLIST, MOTORCYCLIST] {
            assert!(is_rider(rider) && same_parent(rider, PERSON));
        }
        assert!(!is_rider(PERSON) && !is_rider(BICYCLE));
    }
}
