//! COCO's average precision for boxes, worked out as its published evaluation does (IoU 0.5 to 0.95 in steps of 0.05,
//! 101 recall points, the 100 best boxes of a class in a picture, crowd regions and out-of-range sizes ignored).
//! It was checked against `pycocotools` on the same boxes.

use super::Found;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

/// Most boxes of one class counted in a picture.
const MOST: usize = 100;
const IOUS: usize = 10;
/// Object sizes in square pixels, by the outline's area: all, small, medium, large.
const SIZES: [(f64, f64); 4] = [(0.0, 1e10), (0.0, 1024.0), (1024.0, 9216.0), (9216.0, 1e10)];

/// The part of COCO's label file that is read.
#[derive(Deserialize)]
pub struct Truth {
    /// The pictures.
    pub images: Vec<Image>,
    annotations: Vec<Object>,
    categories: Vec<Category>,
}

/// One picture of the label file.
#[derive(Clone, Deserialize)]
pub struct Image {
    /// Its number, by which its objects name it.
    pub id: u64,
    /// Its file.
    pub file_name: String,
}

#[derive(Deserialize)]
struct Object {
    image_id: u64,
    category_id: u32,
    /// Left, top, width and height in pixels.
    bbox: [f64; 4],
    area: f64,
    iscrowd: u8,
}

#[derive(Deserialize)]
struct Category {
    id: u32,
    name: String,
}

/// Reads a label file, its pictures in order of their numbers.
pub fn read(path: &Path) -> Result<Truth> {
    let file = std::fs::File::open(path).context("cannot open the label file")?;
    let mut truth: Truth = serde_json::from_reader(std::io::BufReader::new(file))
        .context("cannot read the label file")?;
    truth.images.sort_by_key(|i| i.id);
    Ok(truth)
}

/// Turns a model's labels into COCO category numbers, which the label file uses.
///
/// RF-DETR numbers its classes by category already (1 is person, 3 is car, up to 90). D-FINE numbers the 80 classes 0 to
/// 79 in the order of their categories (0 is person, 2 is car).
pub enum Numbering {
    /// The label is the category.
    Categories,
    /// The label is a place in this list.
    Places(Vec<u32>),
}

impl Numbering {
    /// The numbering of a model family, or an error for one whose labels this command cannot match to `truth`.
    pub fn of(family: &str, truth: &Truth) -> Result<Numbering> {
        match family {
            "rf-detr" => Ok(Numbering::Categories),
            "d-fine" => {
                let mut ids: Vec<u32> = truth.categories.iter().map(|c| c.id).collect();
                ids.sort_unstable();
                ensure!(
                    ids.len() == 80,
                    "a d-fine model has COCO's 80 classes, but the label file lists {}",
                    ids.len()
                );
                Ok(Numbering::Places(ids))
            }
            other => {
                bail!("cannot score a model of family {other:?}: its class numbers are not known")
            }
        }
    }

    /// The category of a model's label, or `None` for a label that is none of its classes.
    pub fn category(&self, label: u32) -> Option<u32> {
        match self {
            Numbering::Categories => Some(label),
            Numbering::Places(ids) => ids.get(usize::try_from(label).ok()?).copied(),
        }
    }
}

/// One picture's size in pixels as the detector saw it, and its detections.
pub struct Scored<'a> {
    pub size: (f64, f64),
    pub found: &'a [Found],
}

/// One class's detections at one object size, over all pictures: score, and per IoU whether it matched and whether it
/// is left out.
#[derive(Default)]
struct Rows {
    scores: Vec<f64>,
    marks: Vec<[(bool, bool); IOUS]>,
    objects: usize,
}

/// Average precision of `pictures` (by number) against `truth`: over every class, over the classes of `used`, and for
/// each of those by name.
pub fn precision(
    truth: &Truth,
    pictures: &HashMap<u64, Scored<'_>>,
    used: &BTreeSet<u32>,
) -> Value {
    let mut objects: HashMap<(u64, u32), Vec<&Object>> = HashMap::new();
    for o in &truth.annotations {
        objects
            .entry((o.image_id, o.category_id))
            .or_default()
            .push(o);
    }
    // Per class: the mean precision at each object size and IoU, `None` without an object of that size.
    let mut table: BTreeMap<u32, [Option<[f64; IOUS]>; SIZES.len()]> = BTreeMap::new();
    for category in &truth.categories {
        let mut rows: [Rows; SIZES.len()] = Default::default();
        for image in &truth.images {
            let Some(scored) = pictures.get(&image.id) else {
                continue;
            };
            let none = Vec::new();
            let own = objects.get(&(image.id, category.id)).unwrap_or(&none);
            let (w, h) = scored.size;
            let mut boxes: Vec<([f64; 4], f64)> = scored
                .found
                .iter()
                .filter(|f| f.label == category.id)
                .map(|f| {
                    let [l, t, r, b] = f.corners;
                    ([l * w, t * h, (r - l) * w, (b - t) * h], f.score)
                })
                .collect();
            boxes.sort_by(|a, b| b.1.total_cmp(&a.1));
            boxes.truncate(MOST);
            for (rows, size) in rows.iter_mut().zip(SIZES) {
                picture(rows, own, &boxes, size);
            }
        }
        table.insert(category.id, rows.map(|r| curve(&r)));
    }
    let mean =
        |classes: &mut dyn Iterator<Item = u32>, size: usize, ious: std::ops::Range<usize>| {
            let values: Vec<f64> = classes
                .filter_map(|c| table.get(&c)?[size])
                .flat_map(|by_iou| by_iou[ious.clone()].to_vec())
                .collect();
            (!values.is_empty()).then(|| 100.0 * values.iter().sum::<f64>() / values.len() as f64)
        };
    let figures = |classes: &BTreeSet<u32>| {
        let of = |size, ious| mean(&mut classes.iter().copied(), size, ious);
        json!({
            "ap": of(0, 0..IOUS), "ap50": of(0, 0..1), "ap75": of(0, 5..6),
            "ap_small": of(1, 0..IOUS), "ap_medium": of(2, 0..IOUS), "ap_large": of(3, 0..IOUS),
        })
    };
    let every: BTreeSet<u32> = truth.categories.iter().map(|c| c.id).collect();
    let by_class: BTreeMap<&str, Option<f64>> = truth
        .categories
        .iter()
        .filter(|c| used.contains(&c.id))
        .map(|c| {
            (
                c.name.as_str(),
                mean(&mut std::iter::once(c.id), 0, 0..IOUS),
            )
        })
        .collect();
    json!({"all_classes": figures(&every), "server_classes": figures(used), "by_class": by_class})
}

/// Matches one picture's boxes of one class (highest first) to its objects, at each IoU.
fn picture(rows: &mut Rows, own: &[&Object], boxes: &[([f64; 4], f64)], (low, high): (f64, f64)) {
    let outside = |area: f64| area < low || area > high;
    let left_out = |o: &Object| o.iscrowd == 1 || outside(o.area);
    // The objects that count come first, so a box takes one of those before one that is left out.
    let mut order: Vec<&Object> = own.to_vec();
    order.sort_by_key(|o| left_out(o));
    rows.objects += order.iter().filter(|o| !left_out(o)).count();
    let first = rows.marks.len();
    for (b, score) in boxes {
        rows.scores.push(*score);
        rows.marks.push([(false, outside(b[2] * b[3])); IOUS]);
    }
    let marks = &mut rows.marks[first..];
    for (i, least) in (0..IOUS).map(|i| (i, 0.5 + 0.05 * i as f64)) {
        let mut taken = vec![false; order.len()];
        for (n, (b, _)) in boxes.iter().enumerate() {
            let mut best = least.min(1.0 - 1e-10);
            let mut hit: Option<usize> = None;
            for (g, o) in order.iter().enumerate() {
                if taken[g] && o.iscrowd == 0 {
                    continue;
                }
                if hit.is_some_and(|h| !left_out(order[h])) && left_out(o) {
                    break;
                }
                let overlap = iou(b, o);
                if overlap >= best {
                    best = overlap;
                    hit = Some(g);
                }
            }
            if let Some(g) = hit {
                taken[g] = true;
                marks[n][i] = (true, left_out(order[g]));
            }
        }
    }
}

/// Intersection over union; over the box's own area for a crowd region.
fn iou(b: &[f64; 4], o: &Object) -> f64 {
    let t = &o.bbox;
    let across = (b[0] + b[2]).min(t[0] + t[2]) - b[0].max(t[0]);
    let down = (b[1] + b[3]).min(t[1] + t[3]) - b[1].max(t[1]);
    if across <= 0.0 || down <= 0.0 {
        return 0.0;
    }
    let both = across * down;
    let area = b[2] * b[3];
    both / if o.iscrowd == 1 {
        area
    } else {
        area + t[2] * t[3] - both
    }
}

/// Mean precision over the 101 recall points, for each IoU.
fn curve(rows: &Rows) -> Option<[f64; IOUS]> {
    if rows.objects == 0 {
        return None;
    }
    let mut order: Vec<usize> = (0..rows.scores.len()).collect();
    order.sort_by(|&a, &b| rows.scores[b].total_cmp(&rows.scores[a]));
    Some(std::array::from_fn(|i| {
        let (mut right, mut wrong) = (0usize, 0usize);
        let mut recall = Vec::with_capacity(order.len());
        let mut precision = Vec::with_capacity(order.len());
        for &n in &order {
            let (matched, left_out) = rows.marks[n][i];
            if !left_out {
                right += usize::from(matched);
                wrong += usize::from(!matched);
            }
            recall.push(right as f64 / rows.objects as f64);
            precision.push(right as f64 / ((right + wrong) as f64 + f64::EPSILON));
        }
        for n in (1..precision.len()).rev() {
            precision[n - 1] = precision[n - 1].max(precision[n]);
        }
        let points = (0..=100).map(|p| {
            let at = recall.partition_point(|&r| r < f64::from(p) * 0.01);
            precision.get(at).copied().unwrap_or(0.0)
        });
        points.sum::<f64>() / 101.0
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn truth(objects: &str) -> Truth {
        serde_json::from_str(&format!(
            r#"{{"images":[{{"id":7,"file_name":"a.jpg"}}],"categories":[{{"id":1,"name":"person"}},{{"id":3,"name":"car"}}],"annotations":[{objects}]}}"#
        ))
        .unwrap()
    }

    fn ap(truth: &Truth, found: &[Found]) -> Value {
        let size = (100.0, 100.0);
        precision(
            truth,
            &HashMap::from([(7, Scored { size, found })]),
            &BTreeSet::from([1]),
        )
    }

    fn found(corners: [f64; 4], score: f64) -> Found {
        Found {
            corners,
            score,
            label: 1,
        }
    }

    /// A label file with COCO's 80 categories, numbered 1 to 90 with its ten gaps.
    fn eighty() -> Truth {
        let gaps = [12, 26, 29, 30, 45, 66, 68, 69, 71, 83];
        let mut t = truth(TWO);
        t.categories = (1..=90)
            .rev()
            .filter(|id| !gaps.contains(id))
            .map(|id| Category {
                id,
                name: id.to_string(),
            })
            .collect();
        t
    }

    #[test]
    fn each_family_s_labels_become_coco_categories_and_an_unknown_family_is_refused() {
        let t = eighty();
        let rf = Numbering::of("rf-detr", &t).unwrap();
        assert_eq!((rf.category(1), rf.category(90)), (Some(1), Some(90)));
        let dfine = Numbering::of("d-fine", &t).unwrap();
        // Person, car, bird and toothbrush, by classes/coco80.toml and classes/coco.toml.
        for (label, category) in [(0, 1), (2, 3), (14, 16), (79, 90)] {
            assert_eq!(dfine.category(label), Some(category));
        }
        assert_eq!(dfine.category(80), None);
        assert!(Numbering::of("yolox", &t).is_err());
        // Without all 80 classes the places mean nothing.
        assert!(Numbering::of("d-fine", &truth(TWO)).is_err());
    }

    const TWO: &str = r#"{"image_id":7,"category_id":1,"bbox":[10,10,40,40],"area":1600,"iscrowd":0},
        {"image_id":7,"category_id":1,"bbox":[60,60,20,20],"area":400,"iscrowd":0}"#;

    #[test]
    fn exact_boxes_score_full_marks_and_a_class_without_objects_does_not_count() {
        let t = truth(TWO);
        let v = ap(
            &t,
            &[
                found([0.1, 0.1, 0.5, 0.5], 0.9),
                found([0.6, 0.6, 0.8, 0.8], 0.8),
            ],
        );
        // `f64::EPSILON` in the precision keeps it a hair under 100, as in the published evaluation.
        for path in [
            "/all_classes/ap",
            "/server_classes/ap50",
            "/all_classes/ap_small",
            "/by_class/person",
        ] {
            assert!(
                (v.pointer(path).unwrap().as_f64().unwrap() - 100.0).abs() < 1e-6,
                "{path}: {v}"
            );
        }
        assert!(v["all_classes"]["ap_large"].is_null());
    }

    #[test]
    fn a_missed_object_and_a_false_box_cost_what_they_should() {
        let t = truth(TWO);
        // One of two found: precision 1 up to recall 0.5, which is 51 of the 101 points.
        let half = ap(&t, &[found([0.1, 0.1, 0.5, 0.5], 0.9)]);
        assert!((half["all_classes"]["ap"].as_f64().unwrap() - 100.0 * 51.0 / 101.0).abs() < 1e-6);
        // A false box above it halves the precision there.
        let worse = ap(
            &t,
            &[
                found([0.8, 0.0, 0.9, 0.1], 0.95),
                found([0.1, 0.1, 0.5, 0.5], 0.9),
            ],
        );
        assert!((worse["all_classes"]["ap"].as_f64().unwrap() - 50.0 * 51.0 / 101.0).abs() < 1e-6);
    }

    #[test]
    fn a_box_in_a_crowd_region_is_neither_right_nor_wrong() {
        let t = truth(&format!(
            r#"{TWO},{{"image_id":7,"category_id":1,"bbox":[0,80,100,20],"area":2000,"iscrowd":1}}"#
        ));
        let v = ap(
            &t,
            &[
                found([0.2, 0.85, 0.3, 0.95], 0.99),
                found([0.1, 0.1, 0.5, 0.5], 0.9),
                found([0.6, 0.6, 0.8, 0.8], 0.8),
            ],
        );
        assert!(
            (v["all_classes"]["ap"].as_f64().unwrap() - 100.0).abs() < 1e-6,
            "{v}"
        );
    }
}
