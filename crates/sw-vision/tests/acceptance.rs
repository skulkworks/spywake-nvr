use std::fs;
use std::path::Path;
use sw_geom::Rect;
use sw_vision::fake::{FakeDetector, FakeEncoder};
use sw_vision::{
    ClassEntry, ClassMap, Detector, Picture, RawDetection, StillEncoder, VisionError,
    builtin_classes, load_package, package_sha256,
};
use tempfile::TempDir;

const COCO_EXCERPT_TOML: &str = "\
# tools/models/classes/coco.toml: label index (as the model numbers it) = Spywake code
[labels]
1 = 1      # person
2 = 2      # bicycle
3 = 2      # car
16 = 301   # bird
# every index not listed is ignored
";

fn sample_picture(at_us: i64) -> Picture {
    Picture::from_nv12(
        at_us,
        1,
        640,
        360,
        640.0 / 360.0,
        vec![0u8; 640 * 360],
        vec![128u8; 640 * 180],
    )
    .unwrap()
}

fn manifest_json(licence: &str, package_hash: &str, extra_field: Option<&str>) -> String {
    let extra = extra_field.map_or_else(String::new, |field| format!(",\n  {field}"));
    format!(
        r#"{{
  "name": "rf-detr-small",
  "version": "2026.12.1",
  "family": "rf-detr",
  "input": 512,
  "letterbox": "black",
  "compute": ["gpu", "ane"],
  "licence": "{licence}",
  "source": "https://rfdetr.roboflow.com/latest/learn/pretrained/",
  "checkpoint_url": "https://repo.roboflow.com/rfdetr/small_coco/checkpoint_best_regular.pth",
  "checkpoint_sha256": "d81979a9213a2109345158ce9232668df4c1ae52e9b8db3f2ec0a8cbad959b33",
  "classes": "coco",
  "converter": {{ "coremltools": "8.0" }},
  "built": "2026-12-13",
  "package_sha256": "{package_hash}"{extra}
}}"#
    )
}

fn write_test_package(
    dir: &Path,
    file_a: &[u8],
    licence: &str,
    extra_field: Option<&str>,
) -> String {
    let model_dir = dir.join("model.mlmodelc");
    fs::create_dir_all(&model_dir).unwrap();
    fs::write(model_dir.join("a"), file_a).unwrap();
    fs::write(dir.join("classes.toml"), COCO_EXCERPT_TOML).unwrap();

    let hash = package_sha256(&[
        (
            "classes.toml".to_string(),
            COCO_EXCERPT_TOML.as_bytes().to_vec(),
        ),
        ("model.mlmodelc/a".to_string(), file_a.to_vec()),
    ]);
    fs::write(
        dir.join("manifest.json"),
        manifest_json(licence, &hash, extra_field),
    )
    .unwrap();
    hash
}

#[test]
fn picture_geometry_checked() {
    let ok = Picture::from_nv12(
        1_000_000,
        1,
        640,
        360,
        640.0 / 360.0,
        vec![0u8; 640 * 360],
        vec![0u8; 640 * 180],
    );
    assert!(ok.is_ok());

    let short_uv = Picture::from_nv12(
        1_000_000,
        1,
        640,
        360,
        640.0 / 360.0,
        vec![0u8; 640 * 360],
        vec![0u8; 640 * 180 - 1],
    );
    assert_eq!(short_uv.unwrap_err(), VisionError::BadGeometry);
}

#[test]
fn with_luma_reports_stride() {
    let pic = sample_picture(1_000_000);
    let reported = pic.with_luma(|luma, w, h, stride| (luma.len(), w, h, stride));
    assert_eq!(reported, (230_400, 640, 360, 640));
}

#[test]
fn builtin_classes_match_the_table() {
    let expected = vec![
        ClassEntry {
            code: 0,
            name: "unknown".to_string(),
            parent: None,
        },
        ClassEntry {
            code: 1,
            name: "person".to_string(),
            parent: None,
        },
        ClassEntry {
            code: 2,
            name: "vehicle".to_string(),
            parent: None,
        },
        ClassEntry {
            code: 3,
            name: "animal".to_string(),
            parent: None,
        },
        ClassEntry {
            code: 101,
            name: "cyclist".to_string(),
            parent: Some(1),
        },
        ClassEntry {
            code: 102,
            name: "motorcyclist".to_string(),
            parent: Some(1),
        },
        ClassEntry {
            code: 201,
            name: "car".to_string(),
            parent: Some(2),
        },
        ClassEntry {
            code: 202,
            name: "bicycle".to_string(),
            parent: Some(2),
        },
        ClassEntry {
            code: 203,
            name: "motorcycle".to_string(),
            parent: Some(2),
        },
        ClassEntry {
            code: 204,
            name: "bus".to_string(),
            parent: Some(2),
        },
        ClassEntry {
            code: 205,
            name: "truck".to_string(),
            parent: Some(2),
        },
        ClassEntry {
            code: 301,
            name: "bird".to_string(),
            parent: Some(3),
        },
        ClassEntry {
            code: 302,
            name: "cat".to_string(),
            parent: Some(3),
        },
        ClassEntry {
            code: 303,
            name: "dog".to_string(),
            parent: Some(3),
        },
        ClassEntry {
            code: 304,
            name: "bear".to_string(),
            parent: Some(3),
        },
        ClassEntry {
            code: 305,
            name: "deer".to_string(),
            parent: Some(3),
        },
        ClassEntry {
            code: 306,
            name: "mountain lion".to_string(),
            parent: Some(3),
        },
        ClassEntry {
            code: 307,
            name: "bobcat".to_string(),
            parent: Some(3),
        },
        ClassEntry {
            code: 308,
            name: "coyote".to_string(),
            parent: Some(3),
        },
    ];
    assert_eq!(builtin_classes(), expected);
}

#[test]
fn class_map_from_coco_toml() {
    let map = ClassMap::from_toml(COCO_EXCERPT_TOML).unwrap();
    assert_eq!(map.map(1), Some(1));
    assert_eq!(map.map(3), Some(2));
    assert_eq!(map.map(16), Some(301));
    assert_eq!(map.map(62), None);
}

#[test]
fn class_map_rejects_unknown_codes() {
    let err = ClassMap::from_toml("[labels]\n1 = 999\n").unwrap_err();
    assert!(matches!(err, VisionError::BadPackage(_)));
}

#[test]
fn class_map_refuses_code_zero() {
    let err = ClassMap::from_toml("[labels]\n5 = 0\n").unwrap_err();
    assert!(matches!(err, VisionError::BadPackage(_)));
}

#[test]
fn class_map_parse_error_is_one_line() {
    let err = ClassMap::from_toml("[labels]\n1 = 1\nprivate words here\n").unwrap_err();
    let VisionError::BadPackage(msg) = err else {
        panic!("expected BadPackage, got {err:?}");
    };
    assert!(!msg.contains('\n'));
    assert!(!msg.contains('\r'));
    assert!(!msg.contains("private"));
    assert!(msg.contains("line 3"));
    assert!(msg.chars().count() <= 200);
}

#[test]
fn apply_filters_confidence_and_labels() {
    let map = ClassMap::from_toml(COCO_EXCERPT_TOML).unwrap();
    let box_a = Rect::new(0.1, 0.1, 0.2, 0.3).unwrap();
    let box_b = Rect::new(0.2, 0.2, 0.2, 0.2).unwrap();
    let box_c = Rect::new(0.3, 0.3, 0.2, 0.2).unwrap();
    let raw = vec![
        RawDetection {
            rect: box_a,
            confidence: 0.9,
            label: 1,
        },
        RawDetection {
            rect: box_b,
            confidence: 0.1,
            label: 1,
        },
        RawDetection {
            rect: box_c,
            confidence: 0.9,
            label: 62,
        },
    ];
    let kept = map.apply(&raw, 0.15);
    assert_eq!(kept, vec![(box_a, 0.9, 1)]);
}

#[test]
fn fake_detector_follows_script() {
    let box_a = Rect::new(0.2, 0.2, 0.3, 0.4).unwrap();
    let mut detector = FakeDetector::new(Box::new(move |at_us| {
        if at_us == 2_000_000 {
            Err(VisionError::Failed("detector error at 2s".to_string()))
        } else if at_us >= 1_000_000 {
            Ok(vec![RawDetection {
                rect: box_a,
                confidence: 0.85,
                label: 1,
            }])
        } else {
            Ok(vec![])
        }
    }));

    assert_eq!(detector.detect(&sample_picture(500_000)).unwrap(), vec![]);
    assert_eq!(
        detector.detect(&sample_picture(1_500_000)).unwrap(),
        vec![RawDetection {
            rect: box_a,
            confidence: 0.85,
            label: 1,
        }]
    );
    assert_eq!(
        detector.detect(&sample_picture(2_000_000)).unwrap_err(),
        VisionError::Failed("detector error at 2s".to_string())
    );
}

#[test]
fn fake_encoder_is_deterministic() {
    let pic = sample_picture(1_234_567);
    let mut enc = FakeEncoder;
    let first = enc.encode(&pic, 320, 80).unwrap();
    let second = enc.encode(&pic, 320, 80).unwrap();
    assert_eq!(first, second);
    assert_eq!(first.width, 320);
    assert_eq!(first.height, 180);
    assert_eq!(first.media_type, "image/x-fake");
}

#[test]
fn package_hash_is_pinned() {
    let expected = "91c688141277127182b46ac78268e0404ad9de48c847b3f78166843de8117efc";
    let order_ba = vec![
        ("model.mlmodelc/b".to_string(), b"xy".to_vec()),
        ("model.mlmodelc/a".to_string(), Vec::new()),
    ];
    let order_ab = vec![
        ("model.mlmodelc/a".to_string(), Vec::new()),
        ("model.mlmodelc/b".to_string(), b"xy".to_vec()),
    ];
    assert_eq!(package_sha256(&order_ba), expected);
    assert_eq!(package_sha256(&order_ab), expected);
}

#[test]
fn package_hash_sorts_paths_as_bytes() {
    let expected = "3810cecaf21ae30d0aadff43984748b0edb199e0fb855b1e2208b426da9b7701";
    let slash_first = vec![
        ("model.mlmodelc/a/b".to_string(), b"1".to_vec()),
        ("model.mlmodelc/a.b".to_string(), b"2".to_vec()),
    ];
    let dot_first = vec![
        ("model.mlmodelc/a.b".to_string(), b"2".to_vec()),
        ("model.mlmodelc/a/b".to_string(), b"1".to_vec()),
    ];
    assert_eq!(package_sha256(&slash_first), expected);
    assert_eq!(package_sha256(&dot_first), expected);
}

#[test]
fn package_hash_covers_the_class_map() {
    let expected = "3e28192bc5bb17a04be066aa85498ef69823897e1efe8bf08a5809534693610e";
    let classes = b"[labels]\n0 = 1\n";
    assert_eq!(classes.len(), 15);
    let computed = package_sha256(&[
        ("classes.toml".to_string(), classes.to_vec()),
        ("model.mlmodelc/a".to_string(), b"1".to_vec()),
    ]);
    assert_eq!(computed, expected);

    let dir = TempDir::new().unwrap();
    let model_dir = dir.path().join("model.mlmodelc");
    fs::create_dir_all(&model_dir).unwrap();
    fs::write(model_dir.join("a"), b"1").unwrap();
    fs::write(dir.path().join("classes.toml"), classes).unwrap();
    fs::write(
        dir.path().join("manifest.json"),
        manifest_json("Apache-2.0", expected, None),
    )
    .unwrap();

    let (manifest, class_map) = load_package(dir.path()).unwrap();
    assert_eq!(manifest.package_sha256, expected);
    assert_eq!(class_map.map(0), Some(1));
}

#[test]
fn changed_class_map_is_a_hash_mismatch() {
    let expected = "3e28192bc5bb17a04be066aa85498ef69823897e1efe8bf08a5809534693610e";
    let dir = TempDir::new().unwrap();
    let model_dir = dir.path().join("model.mlmodelc");
    fs::create_dir_all(&model_dir).unwrap();
    fs::write(model_dir.join("a"), b"1").unwrap();
    fs::write(
        dir.path().join("classes.toml"),
        b"[labels]\n0 = \"ignore\"\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("manifest.json"),
        manifest_json("Apache-2.0", expected, None),
    )
    .unwrap();

    assert_eq!(
        load_package(dir.path()).unwrap_err(),
        VisionError::HashMismatch
    );
}

#[test]
fn load_accepts_a_good_package() {
    let dir = TempDir::new().unwrap();
    let expected_hash = write_test_package(dir.path(), b"hello", "Apache-2.0", None);

    let (manifest, class_map) = load_package(dir.path()).unwrap();
    let info = manifest.info("gpu");
    assert_eq!(info.id(), "rf-detr-small@2026.12.1");
    assert_eq!(info.package_sha256, expected_hash);
    assert_eq!(class_map.map(1), Some(1));
}

#[test]
fn load_refuses_a_changed_file() {
    let dir = TempDir::new().unwrap();
    write_test_package(dir.path(), b"hello", "Apache-2.0", None);
    fs::write(dir.path().join("model.mlmodelc/a"), b"hellp").unwrap();

    assert_eq!(
        load_package(dir.path()).unwrap_err(),
        VisionError::HashMismatch
    );
}

#[test]
fn load_refuses_a_licence() {
    let dir = TempDir::new().unwrap();
    write_test_package(dir.path(), b"hello", "CC-BY-NC-4.0", None);

    assert_eq!(
        load_package(dir.path()).unwrap_err(),
        VisionError::Licence("CC-BY-NC-4.0".to_string())
    );
}

#[test]
fn load_refuses_unknown_fields() {
    let dir = TempDir::new().unwrap();
    write_test_package(
        dir.path(),
        b"hello",
        "Apache-2.0",
        Some(r#""token": "secret""#),
    );

    assert!(matches!(
        load_package(dir.path()).unwrap_err(),
        VisionError::BadPackage(_)
    ));
}
