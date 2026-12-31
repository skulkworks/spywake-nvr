//! Which recognised things start a recording: a camera's `record_classes`.

use sw_geom::{ClassCode, parent};

/// The most class codes a camera's `record_classes` may list.
pub const MAX_RECORD_CLASSES: usize = 32;

/// In a `record_classes` list, the top-level class `parent` with no kind of its own: `parent × 100` (300 for Animals),
/// which no real kind is. It matches a detection labelled `parent` itself and none of its kinds:
/// 300 is Other animals, a plain Animal (a horse, a sheep, a cow with stock models), so a list can say "every animal
/// but cats" as the other kinds and 300. It isn't a class, and `/info.classes` doesn't list it.
pub fn no_kind(parent: ClassCode) -> ClassCode {
    parent.saturating_mul(100)
}

/// Which object incidents start a recording on streams that record around events: any (the default, and the only
/// behaviour before record classes), or only those with a class in a list, where a parent class (person, vehicle,
/// animal) covers its children (cat, dog under animal) and [`no_kind`] of a parent (300) stands for the parent with no
/// kind. An empty list records no object incident; plain motion is decided apart
/// ([`crate::IncidentSettings::motion_records`]).
///
/// It holds its list in place so the settings stay `Copy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordClasses {
    /// `None` for any; otherwise how many of `codes` are used.
    len: Option<u8>,
    /// The listed codes in `codes[..len]`, the rest zero.
    codes: [ClassCode; MAX_RECORD_CLASSES],
}

impl RecordClasses {
    /// Any recognised thing starts a recording.
    pub const ANY: RecordClasses = RecordClasses {
        len: None,
        codes: [0; MAX_RECORD_CLASSES],
    };

    /// Only things with one of `codes` (or with a parent among them) start a recording; `None` when `codes` lists more
    /// than [`MAX_RECORD_CLASSES`].
    pub fn only(codes: &[ClassCode]) -> Option<RecordClasses> {
        let len = u8::try_from(codes.len())
            .ok()
            .filter(|_| codes.len() <= MAX_RECORD_CLASSES)?;
        let mut list = [0; MAX_RECORD_CLASSES];
        list[..codes.len()].copy_from_slice(codes);
        Some(RecordClasses {
            len: Some(len),
            codes: list,
        })
    }

    /// The listed codes, or `None` for any.
    pub fn codes(&self) -> Option<&[ClassCode]> {
        self.len.map(|len| &self.codes[..usize::from(len)])
    }

    /// Whether a thing of `class` starts a recording: always for any, otherwise when `class` or its parent is listed,
    /// or `class` is a top-level class and its [`no_kind`] code is listed. Unknown (code 0) starts one only for any.
    pub fn records(&self, class: ClassCode) -> bool {
        match self.codes() {
            None => true,
            Some(codes) => {
                codes.contains(&class)
                    || codes.contains(&parent(class))
                    || (class != 0 && class < 100 && codes.contains(&no_kind(class)))
            }
        }
    }

    /// Whether any of `classes` starts a recording ([`RecordClasses::records`]).
    pub fn records_any(&self, classes: &[ClassCode]) -> bool {
        classes.iter().any(|&class| self.records(class))
    }
}

impl Default for RecordClasses {
    fn default() -> Self {
        RecordClasses::ANY
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_geom::{ANIMAL, PERSON, UNKNOWN, VEHICLE};

    const CAT: ClassCode = 302;
    const DOG: ClassCode = 303;

    #[test]
    fn any_records_everything_unknown_included() {
        let any = RecordClasses::default();
        assert_eq!(any, RecordClasses::ANY);
        assert_eq!(any.codes(), None);
        for class in [UNKNOWN, PERSON, VEHICLE, ANIMAL, CAT, DOG] {
            assert!(any.records(class), "{class}");
        }
    }

    #[test]
    fn a_parent_covers_its_children_and_a_child_only_itself() {
        let animals = RecordClasses::only(&[ANIMAL]).unwrap();
        assert!(animals.records(ANIMAL) && animals.records(CAT) && animals.records(DOG));
        assert!(!animals.records(PERSON) && !animals.records(UNKNOWN));

        let cats = RecordClasses::only(&[CAT]).unwrap();
        assert!(cats.records(CAT));
        assert!(!cats.records(DOG) && !cats.records(ANIMAL));
        assert!(cats.records_any(&[UNKNOWN, CAT]));
        assert!(!cats.records_any(&[UNKNOWN, DOG]));
    }

    /// `parent × 100` is the class with no kind of its own: 300 records a plain Animal and no kind,
    /// while Animals (3) still records plain Animal and every kind.
    #[test]
    fn other_animals_is_an_animal_with_no_kind() {
        const OTHER_ANIMALS: ClassCode = 300;
        let other = RecordClasses::only(&[OTHER_ANIMALS]).unwrap();
        assert!(other.records(ANIMAL));
        assert!(
            !other.records(CAT)
                && !other.records(DOG)
                && !other.records(PERSON)
                && !other.records(UNKNOWN)
        );

        // All animals but cats: the other kinds and 300.
        let but_cats =
            RecordClasses::only(&[OTHER_ANIMALS, 301, DOG, 304, 305, 306, 307, 308]).unwrap();
        assert!(but_cats.records(ANIMAL) && but_cats.records(DOG));
        assert!(!but_cats.records(CAT));

        // Named kinds alone leave a plain Animal out.
        assert!(!RecordClasses::only(&[CAT, DOG]).unwrap().records(ANIMAL));
        let animals = RecordClasses::only(&[ANIMAL]).unwrap();
        assert!(animals.records(ANIMAL) && animals.records(CAT));
    }

    #[test]
    fn an_empty_list_records_nothing_and_a_long_one_is_refused() {
        let none = RecordClasses::only(&[]).unwrap();
        assert_eq!(none.codes(), Some(&[][..]));
        assert!(!none.records(PERSON) && !none.records(UNKNOWN));
        assert_ne!(none, RecordClasses::ANY);

        let full: Vec<ClassCode> = (1..=MAX_RECORD_CLASSES as ClassCode).collect();
        assert_eq!(RecordClasses::only(&full).unwrap().codes(), Some(&full[..]));
        let over: Vec<ClassCode> = (1..=MAX_RECORD_CLASSES as ClassCode + 1).collect();
        assert_eq!(RecordClasses::only(&over), None);
    }
}
