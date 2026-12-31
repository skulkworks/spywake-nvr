//! What a camera says it sees: the scene description of an ONVIF metadata stream (`tt:MetadataStream` with
//! `tt:VideoAnalytics/tt:Frame/tt:Object`), as the ONVIF Analytics Service Specification 22.06, section 5.1, has it.
//!
//! [`parse`] reads one document into [`Scene`]s: where each object is, as fractions of the picture from its top left, and
//! which of Spywake's classes it is. It keeps nothing between documents: what an object without a class or a place means is
//! for whoever keeps the scenes. A document comes from outside: its size, its elements, its scenes and their objects are
//! bounded, a document with a DTD is refused, and nothing of what it says is logged.
use std::sync::LazyLock;

use roxmltree::{Document, Node, ParsingOptions};
use sw_geom::{ANIMAL, BICYCLE, ClassCode, MOTORCYCLE, PERSON, Rect, VEHICLE, parent};

/// The longest document read, in bytes. A scene with forty people in full detail is about 40 KB.
pub const MAX_DOCUMENT_BYTES: usize = 256 * 1024;
/// The most elements and texts of one document.
const MAX_NODES: u32 = 20_000;
/// The most scenes of one document.
const MAX_SCENES: usize = 64;
/// The most objects of one scene.
pub const MAX_OBJECTS: usize = 128;
/// The most names of classes looked at for one object, in each of the places they may be.
const MAX_NAMES: usize = 16;
/// A kind (`Car`) named beside a surer general class (`Vehicle`) is taken from this likelihood on.
const KIND_FROM: f32 = 0.5;

/// One moment the camera describes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    /// The time of the picture it describes, by the camera's clock, in Unix microseconds; `None` when it names none that
    /// can be read.
    pub camera_us: Option<i64>,
    /// What is there. A scene with nothing in it says that nothing is.
    pub objects: Vec<Object>,
    /// Objects the camera has forgotten.
    pub deleted: Vec<i64>,
}

/// One object of a scene.
#[derive(Clone, Debug, PartialEq)]
pub struct Object {
    /// The camera's number for it, the same from scene to scene; `None` when it gives none.
    pub id: Option<i64>,
    /// Where it is, as fractions of the picture; `None` when the camera doesn't say.
    pub rect: Option<Rect>,
    /// What it is.
    pub kind: Kind,
    /// It has stopped and won't be listed again until it changes.
    pub idle: bool,
}

/// What a camera calls an object.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// One of our classes, and how sure the camera is of it, 0 to 1. One without a likelihood means 1, as the
    /// specification says.
    Known(ClassCode, f32),
    /// Something we have no class for.
    Unknown,
    /// The camera doesn't say, or not in this scene.
    Unsaid,
}

/// Why a document can't be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unreadable {
    /// It is longer than [`MAX_DOCUMENT_BYTES`].
    #[error("too long")]
    TooLong,
    /// It isn't text, isn't XML or has too many elements.
    #[error("not readable as XML")]
    NotXml,
}

/// The class a camera's name for a thing means. Names are compared by their letters alone, whatever their case; the
/// specification's own old spelling `Vehical` is one of them.
pub fn class_of(name: &str) -> Option<ClassCode> {
    // The longest name known is shorter than this.
    let mut letters = String::with_capacity(24);
    for c in name.chars().filter(char::is_ascii_alphabetic) {
        if letters.len() == 24 {
            return None;
        }
        letters.push(c.to_ascii_lowercase());
    }
    Some(match letters.as_str() {
        "human" | "person" | "people" | "pedestrian" | "humanbody" | "body" | "face"
        | "humanface" | "head" | "man" | "woman" | "child" | "adult" => PERSON,
        // Someone riding is made of a person and what they ride, further on (`sw_track`'s rider rule), so here they are a
        // person.
        "cyclist" | "bicyclist" | "motorcyclist" | "rider" => PERSON,
        "vehicle" | "vehical" | "motorvehicle" | "nonmotorvehicle" | "twowheeler" => VEHICLE,
        "car" | "automobile" | "sedan" | "suv" | "van" | "minivan" | "taxi" => CAR,
        "truck" | "lorry" | "pickup" | "pickuptruck" | "heavytruck" => TRUCK,
        "bus" | "coach" | "minibus" => BUS,
        "bicycle" | "bike" | "cycle" => BICYCLE,
        "motorcycle" | "motorbike" | "scooter" | "moped" => MOTORCYCLE,
        "animal" | "pet" => ANIMAL,
        // Every kind of animal by its own name (dog, cat, deer, …).
        other => {
            let animal = ANIMALS.iter().find(|(name, _)| name == other);
            return animal.map(|(_, code)| *code);
        }
    })
}

/// The animals of `sw_geom`, by the letters of their names.
static ANIMALS: LazyLock<Vec<(String, ClassCode)>> = LazyLock::new(|| {
    sw_geom::builtin_classes()
        .into_iter()
        .filter(|c| parent(c.code) == ANIMAL)
        .map(|c| (c.name.replace(' ', ""), c.code))
        .collect()
});

/// Kinds of vehicles that have no name in `sw_geom`, by their codes there (checked by a test).
const CAR: ClassCode = 201;
const BUS: ClassCode = 204;
const TRUCK: ClassCode = 205;

/// Reads one document of a metadata stream. One without a scene description, such as one with events alone, has no scenes;
/// nor has a frame that only says in which cells something moved, which isn't a look that found nothing.
pub fn parse(document: &[u8]) -> Result<Vec<Scene>, Unreadable> {
    if document.len() > MAX_DOCUMENT_BYTES {
        return Err(Unreadable::TooLong);
    }
    let text = std::str::from_utf8(document).map_err(|_| Unreadable::NotXml)?;
    // Some cameras end a document with a zero byte or two, or begin it with a byte order mark.
    let text = text
        .trim_start_matches('\u{feff}')
        .trim_end_matches(['\0', ' ', '\r', '\n', '\t']);
    let options = ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_NODES,
        ..ParsingOptions::default()
    };
    let document = Document::parse_with_options(text, options).map_err(|_| Unreadable::NotXml)?;
    // By local names: cameras differ in the prefixes and even in the namespace they give them.
    let analytics = children(document.root_element(), "VideoAnalytics");
    Ok(analytics
        .flat_map(|a| children(a, "Frame"))
        .filter(|frame| !cells_alone(*frame))
        .take(MAX_SCENES)
        .map(scene)
        .collect())
}

/// Whether a frame says where something moved (`Extension/MotionInCells`) and not a word about objects. Cameras that only
/// watch for movement send nothing else (seen on a Dahua camera, 31 December 2026).
fn cells_alone(frame: Node<'_, '_>) -> bool {
    let mut cells = children(frame, "MotionInCells")
        .chain(children(frame, "Extension").flat_map(|e| children(e, "MotionInCells")));
    cells.next().is_some()
        && child(frame, "Object").is_none()
        && child(frame, "ObjectTree").is_none()
}

/// The elements of this name inside `node`, however they are capitalised: cameras differ in that too.
fn children<'a, 'i>(
    node: Node<'a, 'i>,
    name: &'static str,
) -> impl Iterator<Item = Node<'a, 'i>> + use<'a, 'i> {
    node.children()
        .filter(move |n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case(name))
}

fn child<'a, 'i>(node: Node<'a, 'i>, name: &'static str) -> Option<Node<'a, 'i>> {
    children(node, name).next()
}

fn number(node: Node<'_, '_>, name: &str) -> Option<f64> {
    let value: f64 = node.attribute(name)?.trim().parse().ok()?;
    value.is_finite().then_some(value)
}

fn id(node: Node<'_, '_>) -> Option<i64> {
    node.attribute("ObjectId")?.trim().parse().ok()
}

fn scene(frame: Node<'_, '_>) -> Scene {
    let whole = Place::PICTURE.within(child(frame, "Transformation"));
    Scene {
        camera_us: frame
            .attribute("UtcTime")
            .and_then(crate::events::parse_iso_utc_us),
        objects: children(frame, "Object")
            // What is marked as removed isn't there any more: the box says where it was.
            .filter(|o| !behaves(*o, "Removed"))
            .take(MAX_OBJECTS)
            .map(|o| object(o, whole))
            .collect(),
        deleted: children(frame, "ObjectTree")
            .flat_map(|tree| children(tree, "Delete"))
            .chain(children(frame, "Object").filter(|o| behaves(*o, "Removed")))
            .filter_map(id)
            .take(MAX_OBJECTS)
            .collect(),
    }
}

fn behaves(object: Node<'_, '_>, how: &'static str) -> bool {
    child(object, "Behaviour").is_some_and(|b| child(b, how).is_some())
}

fn object(object: Node<'_, '_>, scene: Place) -> Object {
    let appearance = child(object, "Appearance");
    let rect = appearance.and_then(|a| {
        let place = scene.within(child(a, "Transformation"));
        let bounds = child(child(a, "Shape")?, "BoundingBox")?;
        let side = |name| number(bounds, name);
        place.rect(side("left")?, side("top")?, side("right")?, side("bottom")?)
    });
    Object {
        id: id(object),
        rect,
        kind: appearance.map_or(Kind::Unsaid, kind),
        idle: behaves(object, "Idle"),
    }
}

/// The surest class an object is given that we know, or the surest kind of it named beside it.
fn kind(appearance: Node<'_, '_>) -> Kind {
    let mut said = false;
    let mut known: Vec<(ClassCode, f32)> = Vec::new();
    let mut add = |name: Option<&str>, likelihood: Option<&str>| {
        let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else {
            return;
        };
        said = true;
        if let Some(class) = class_of(name) {
            known.push((class, sureness(likelihood)));
        }
    };
    for class in children(appearance, "Class").take(MAX_NAMES) {
        // As written since 2017: <Type Likelihood="0.8">Human</Type>.
        for each in children(class, "Type").take(MAX_NAMES) {
            add(each.text(), each.attribute("Likelihood"));
        }
        // As written before: <ClassCandidate><Type>Human</Type><Likelihood>0.8</Likelihood></ClassCandidate>, and other
        // names under Extension/OtherTypes.
        let others = children(class, "Extension").flat_map(|e| children(e, "OtherTypes"));
        for each in children(class, "ClassCandidate")
            .chain(others)
            .take(MAX_NAMES)
        {
            add(
                child(each, "Type").and_then(|n| n.text()),
                child(each, "Likelihood").and_then(|n| n.text()),
            );
        }
    }
    // A vehicle's own description is a class too, where the camera gives no other.
    let vehicles = children(appearance, "VehicleInfo").flat_map(|v| children(v, "Type"));
    for each in vehicles.take(MAX_NAMES) {
        add(each.text(), each.attribute("Likelihood"));
    }
    let Some(&(best, sure)) = known.iter().reduce(|a, b| if b.1 > a.1 { b } else { a }) else {
        return if said { Kind::Unknown } else { Kind::Unsaid };
    };
    let finer = known
        .iter()
        .filter(|(class, likelihood)| {
            *class != best && parent(*class) == best && *likelihood >= KIND_FROM
        })
        .reduce(|a, b| if b.1 > a.1 { b } else { a });
    Kind::Known(finer.map_or(best, |(class, _)| *class), sure)
}

/// A likelihood from 0 to 1; one above 1 is taken as percent, and none, or one that isn't a number, as sure.
fn sureness(text: Option<&str>) -> f32 {
    let value = text.and_then(|t| t.trim().parse::<f32>().ok());
    match value.filter(|v| v.is_finite()) {
        Some(v) if v > 1.0 => (v / 100.0).min(1.0),
        Some(v) => v.max(0.0),
        None => 1.0,
    }
}

/// How coordinates are placed on ONVIF's picture, which goes from -1 to 1 with y upwards: `scale` times them plus `by`.
#[derive(Clone, Copy)]
struct Place {
    scale: (f64, f64),
    by: (f64, f64),
}

impl Place {
    const PICTURE: Place = Place {
        scale: (1.0, 1.0),
        by: (0.0, 0.0),
    };

    /// With a `Transformation` inside this one.
    fn within(self, inner: Option<Node<'_, '_>>) -> Place {
        let Some(inner) = inner else { return self };
        let vector = |name, or: f64| {
            let node = child(inner, name);
            let part = |axis| node.and_then(|n| number(n, axis)).unwrap_or(or);
            (part("x"), part("y"))
        };
        let (scale, by) = (vector("Scale", 1.0), vector("Translate", 0.0));
        Place {
            scale: (self.scale.0 * scale.0, self.scale.1 * scale.1),
            by: (
                self.scale.0 * by.0 + self.by.0,
                self.scale.1 * by.1 + self.by.1,
            ),
        }
    }

    /// The box with these sides as fractions of the picture from its top left; `None` when nothing of it is in the
    /// picture. Whichever of two sides comes first: cameras don't agree on that.
    fn rect(self, left: f64, top: f64, right: f64, bottom: f64) -> Option<Rect> {
        let x = |v: f64| (v * self.scale.0 + self.by.0 + 1.0) / 2.0;
        let y = |v: f64| (1.0 - (v * self.scale.1 + self.by.1)) / 2.0;
        let order = |a: f64, b: f64| (a.min(b), a.max(b));
        let ((left, right), (top, bottom)) = (order(x(left), x(right)), order(y(top), y(bottom)));
        // Clipped before it is made smaller, so that no value is too large for it.
        let clip = |v: f64| v.clamp(0.0, 1.0) as f32;
        let (x, y) = (clip(left), clip(top));
        Rect::new(x, y, clip(right) - x, clip(bottom) - y).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(frames: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><tt:MetadataStream xmlns:tt="http://www.onvif.org/ver10/schema"><tt:VideoAnalytics>{frames}</tt:VideoAnalytics></tt:MetadataStream>"#
        )
    }

    fn one(object: &str) -> Object {
        let text = document(&format!(
            r#"<tt:Frame UtcTime="2026-12-31T10:00:00.5Z"><tt:Transformation><tt:Translate x="-1.0" y="-1.0"/><tt:Scale x="0.00625" y="0.0083333333"/></tt:Transformation>{object}</tt:Frame>"#
        ));
        let mut scenes = parse(text.as_bytes()).unwrap();
        assert_eq!(scenes.len(), 1);
        assert_eq!(scenes[0].objects.len(), 1);
        scenes.remove(0).objects.remove(0)
    }

    fn class(inner: &str) -> Kind {
        one(&format!(
            r#"<tt:Object ObjectId="1"><tt:Appearance>{inner}</tt:Appearance></tt:Object>"#
        ))
        .kind
    }

    fn near(rect: Option<Rect>, want: [f32; 4]) {
        let r = rect.expect("a place");
        for (got, want) in [r.x, r.y, r.w, r.h].into_iter().zip(want) {
            assert!((got - want).abs() < 1e-4, "{r:?} for {want}");
        }
    }

    /// The specification's own example: a picture of 320 by 240 counted from the lower left.
    #[test]
    fn a_box_is_placed_by_the_scenes_transformation() {
        let object = one(
            r#"<tt:Object ObjectId="12"><tt:Appearance><tt:Shape><tt:BoundingBox left="20.0" top="180.0" right="100.0" bottom="30.0"/><tt:CenterOfGravity x="60.0" y="80.0"/></tt:Shape><tt:Class><tt:Type Likelihood="0.9">Vehicle</tt:Type></tt:Class></tt:Appearance></tt:Object>"#,
        );
        assert_eq!((object.id, object.idle), (Some(12), false));
        assert_eq!(object.kind, Kind::Known(VEHICLE, 0.9));
        near(object.rect, [0.0625, 0.25, 0.25, 0.625]);
    }

    /// Without a transformation the box is on ONVIF's own picture; one inside the object comes on top of the scene's; sides
    /// the wrong way round are put right; and what is outside the picture is cut off.
    #[test]
    fn places_without_and_with_more_transformations() {
        let place = |frame: &str, inner: &str, sides: &str| {
            let text = document(&format!(
                r#"<tt:Frame>{frame}<tt:Object><tt:Appearance>{inner}<tt:Shape><tt:BoundingBox {sides}/></tt:Shape></tt:Appearance></tt:Object></tt:Frame>"#
            ));
            parse(text.as_bytes()).unwrap()[0].objects[0].rect
        };
        let sides = r#"left="-0.5" top="0.5" right="0.5" bottom="-1""#;
        near(place("", "", sides), [0.25, 0.25, 0.5, 0.75]);
        let swapped = r#"left="0.5" top="-1" right="-0.5" bottom="0.5""#;
        near(place("", "", swapped), [0.25, 0.25, 0.5, 0.75]);
        // y counted downwards from the top, as some cameras do with a negative scale.
        let down = r#"<tt:Transformation><tt:Translate x="-1" y="1"/><tt:Scale x="0.002" y="-0.002"/></tt:Transformation>"#;
        near(
            place(down, "", r#"left="100" top="200" right="300" bottom="600""#),
            [0.1, 0.2, 0.2, 0.4],
        );
        let half = r#"<tt:Transformation><tt:Translate x="0.5" y="0"/><tt:Scale x="0.5" y="0.5"/></tt:Transformation>"#;
        near(
            place("", half, r#"left="-1" top="1" right="1" bottom="-1""#),
            [0.5, 0.25, 0.5, 0.5],
        );
        near(
            place("", "", r#"left="-9e300" top="3" right="0" bottom="0""#),
            [0.0, 0.0, 0.5, 0.5],
        );
        for nowhere in [
            r#"left="2" top="1" right="3" bottom="0""#,
            r#"left="0" top="0" right="0" bottom="0""#,
            r#"left="NaN" top="1" right="1" bottom="0""#,
            r#"left="0" top="1" right="1""#,
        ] {
            assert_eq!(place("", "", nowhere), None, "{nowhere}");
        }
    }

    #[test]
    fn classes_in_the_old_and_the_new_spelling() {
        let candidate = |name: &str, likelihood: &str| {
            format!("<tt:ClassCandidate><tt:Type>{name}</tt:Type>{likelihood}</tt:ClassCandidate>")
        };
        let old = format!(
            "<tt:Class>{}{}</tt:Class>",
            candidate("Vehical", "<tt:Likelihood>0.2</tt:Likelihood>"),
            candidate("Human", "<tt:Likelihood>0.7</tt:Likelihood>")
        );
        assert_eq!(class(&old), Kind::Known(PERSON, 0.7));
        assert_eq!(
            class(&format!("<tt:Class>{}</tt:Class>", candidate("Animal", ""))),
            Kind::Known(ANIMAL, 1.0)
        );
        let new = r#"<tt:Class><tt:Type Likelihood="0.8">Vehicle</tt:Type><tt:Type Likelihood="0.75">Car</tt:Type><tt:Type Likelihood="0.3">Truck</tt:Type></tt:Class>"#;
        assert_eq!(class(new), Kind::Known(CAR, 0.8));
        assert_eq!(
            class("<tt:Class><tt:Type>Bike</tt:Type></tt:Class>"),
            Kind::Known(BICYCLE, 1.0)
        );
        assert_eq!(
            class(
                r#"<tt:Class><tt:Type Likelihood="0.9">Umbrella</tt:Type><tt:Type Likelihood="85">Face</tt:Type></tt:Class>"#
            ),
            Kind::Known(PERSON, 0.85)
        );
        assert_eq!(
            class("<tt:Class><tt:Type>LicensePlate</tt:Type></tt:Class>"),
            Kind::Unknown
        );
        assert_eq!(class(""), Kind::Unsaid);
        assert_eq!(
            class(r#"<tt:VehicleInfo><tt:Type Likelihood="0.9">Bus</tt:Type></tt:VehicleInfo>"#),
            Kind::Known(BUS, 0.9)
        );
    }

    /// Every class a name leads to is in the table, under the name it has there.
    #[test]
    fn names_lead_to_classes_that_exist() {
        let table = sw_geom::builtin_classes();
        for (name, class) in [
            ("car", CAR),
            ("bus", BUS),
            ("truck", TRUCK),
            ("bicycle", BICYCLE),
            ("motorcycle", MOTORCYCLE),
            ("person", PERSON),
            ("vehicle", VEHICLE),
            ("animal", ANIMAL),
        ] {
            assert_eq!(class_of(name), Some(class));
            assert!(table.iter().any(|c| c.code == class && c.name == name));
        }
        assert_eq!(class_of("Dog"), Some(303));
        assert_eq!(class_of("Deer"), Some(305));
        assert_eq!(class_of("Mountain Lion"), Some(306));
        assert_eq!(class_of("unknown"), None);
        assert_eq!(class_of(&"x".repeat(10_000)), None);
    }

    #[test]
    fn times_idle_removed_and_deleted_objects() {
        let text = document(
            r#"<tt:Frame UtcTime="2026-12-31T10:00:00.500Z"><tt:Object ObjectId="1"><tt:Behaviour><tt:Idle/></tt:Behaviour></tt:Object><tt:Object ObjectId="2"><tt:Behaviour><tt:Removed/></tt:Behaviour></tt:Object><tt:ObjectTree><tt:Delete ObjectId="7"/></tt:ObjectTree></tt:Frame><tt:Frame UtcTime="yesterday"/>"#,
        );
        let scenes = parse(text.as_bytes()).unwrap();
        assert_eq!(scenes[0].camera_us, Some(1_798_711_200_500_000));
        assert_eq!(scenes[0].objects.len(), 1);
        assert!(scenes[0].objects[0].idle);
        assert_eq!(scenes[0].deleted, [7, 2]);
        assert_eq!(scenes[1], Scene::default());
    }

    /// What a camera, or somebody in its place, could send to do harm costs its document and nothing more.
    #[test]
    fn hostile_documents_are_refused_or_cut_short() {
        assert_eq!(
            parse(&vec![b'<'; MAX_DOCUMENT_BYTES + 1]),
            Err(Unreadable::TooLong)
        );
        let deep = format!("{}{}", "<a>".repeat(30_000), "</a>".repeat(30_000));
        let laughs = r#"<!DOCTYPE a [<!ENTITY b "bbbb">]><a>&b;</a>"#;
        for bad in [
            &b""[..],
            b"\xff\xfe",
            b"<a>",
            b"RIFF",
            deep.as_bytes(),
            laughs.as_bytes(),
        ] {
            assert_eq!(parse(bad), Err(Unreadable::NotXml));
        }
        let crowd = document(&format!(
            "<tt:Frame>{}</tt:Frame>",
            "<tt:Object/>".repeat(MAX_OBJECTS + 50)
        ));
        assert_eq!(
            parse(crowd.as_bytes()).unwrap()[0].objects.len(),
            MAX_OBJECTS
        );
        let many = document(&"<tt:Frame/>".repeat(MAX_SCENES + 5));
        assert_eq!(parse(many.as_bytes()).unwrap().len(), MAX_SCENES);
        // Movement by cells alone, as a camera that finds no objects sends it: no scene, unlike a frame with nothing in it.
        let cells = r#"<tt:MetaDataStream xmlns:tt="http://www.onvif.org/ver10/schema"><tt:VideoAnalytics><tt:Frame UtcTime="2026-12-31T10:00:00Z"><tt:Transformation><tt:Translate x="-1" y="-1"/></tt:Transformation><tt:Extension><tt:MotionInCells Columns="22" Rows="18" Cells="zwA="/></tt:Extension></tt:Frame></tt:VideoAnalytics></tt:MetaDataStream>"#;
        assert_eq!(parse(cells.as_bytes()), Ok(vec![]));
        let nothing = cells.replace("MotionInCells", "Nothing");
        assert_eq!(parse(nothing.as_bytes()).unwrap().len(), 1);
        // Events alone are no scenes, and a zero at the end is no harm.
        assert_eq!(
            parse(b"<MetadataStream><Event/></MetadataStream>\0"),
            Ok(vec![])
        );
    }
}
