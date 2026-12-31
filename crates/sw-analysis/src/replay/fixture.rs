//! Fakes for the replay command's tests, compiled only with the `test-fixtures` feature (which only test builds
//! enable): a decoder painting a person who walks across the picture once a minute, and a detector that sees them.

use std::sync::Arc;

use sw_geom::{Rect, Us};
use sw_vision::fake::{FakeDecoder, FakeDetector};
use sw_vision::{ClassMap, Decoder, RawDetection};

use super::TestFixture;
use crate::runtime::LoadedDetector;

/// The environment variable a test sets to ask for the fakes.
const VARIABLE: &str = "SW_TEST_REPLAY_FIXTURE";

/// The fakes, when the test asked for them.
pub(super) fn from_env() -> Option<TestFixture> {
    std::env::var_os(VARIABLE)?;
    Some(fakes())
}

/// The fakes: [`paint`] decoded at 160×90 (with a 1920×1080 native picture when tiles are enabled), and a detector
/// seeing [`walker`] on full pictures and a distant small walker ([`distant_walker`]) on native tiles, both as model
/// label 1.
pub fn fakes() -> TestFixture {
    TestFixture {
        decoder,
        detector: Arc::new(|| {
            Ok(LoadedDetector {
                detector: Box::new(FakeDetector::with_picture(Box::new(|pic| {
                    Ok(raw_for_picture(pic))
                }))),
                classes: ClassMap::from_toml("[labels]\n1 = 1\n")?,
            })
        }),
    }
}

/// A person (model label 1) walking right for 10 s in every minute.
pub fn walker(t: Us) -> Option<Rect> {
    let phase = t.rem_euclid(60_000_000);
    if phase >= 10_000_000 {
        return None;
    }
    // Under 10 s, so the fraction is exact enough and in range.
    let x = 0.1 + 0.6 * (phase as f32 / 10_000_000.0);
    Rect::new(x, 0.4, 0.08, 0.3).ok()
}

/// A distant small person (height 0.04) walking right at seconds 30..40 of every minute, detected only on tiles.
fn distant_walker(t: Us) -> Option<Rect> {
    let phase = t.rem_euclid(60_000_000);
    if !(30_000_000..40_000_000).contains(&phase) {
        return None;
    }
    let x = 0.65 + 0.12 * ((phase - 30_000_000) as f32 / 10_000_000.0);
    Rect::new(x, 0.25, 0.03, 0.04).ok()
}

fn raw_for_picture(pic: &sw_vision::Picture) -> Vec<RawDetection> {
    let t = pic.at_us();
    if !pic.is_cropped() {
        return walker(t)
            .map(|rect| RawDetection {
                rect,
                confidence: 0.8,
                label: 1,
            })
            .into_iter()
            .collect();
    }
    let Some(sm) = distant_walker(t) else {
        return Vec::new();
    };
    let (ox, oy) = pic.crop_origin();
    let (nw, nh) = pic.source_size();
    let (tw, th) = (f64::from(pic.width()), f64::from(pic.height()));
    let gx0 = f64::from(sm.x) * f64::from(nw);
    let gy0 = f64::from(sm.y) * f64::from(nh);
    let gx1 = f64::from(sm.right()) * f64::from(nw);
    let gy1 = f64::from(sm.bottom()) * f64::from(nh);
    let tx0 = f64::from(ox);
    let ty0 = f64::from(oy);
    if gx0 >= tx0
        && gy0 >= ty0
        && gx1 <= tx0 + tw
        && gy1 <= ty0 + th
        && let Ok(local) = Rect::from_corners(
            ((gx0 - tx0) / tw) as f32,
            ((gy0 - ty0) / th) as f32,
            ((gx1 - tx0) / tw) as f32,
            ((gy1 - ty0) / th) as f32,
        )
    {
        return vec![RawDetection {
            rect: local,
            confidence: 0.85,
            label: 1,
        }];
    }
    Vec::new()
}

const WIDTH: u16 = 160;
const HEIGHT: u16 = 90;
const NATIVE_WIDTH: u16 = 1920;
const NATIVE_HEIGHT: u16 = 1080;

fn decoder() -> Box<dyn Decoder> {
    Box::new(
        FakeDecoder::new(WIDTH, HEIGHT, Box::new(paint)).with_native(
            NATIVE_WIDTH,
            NATIVE_HEIGHT,
            Box::new(|t, y| {
                paint_size(t, y, usize::from(NATIVE_WIDTH), usize::from(NATIVE_HEIGHT))
            }),
        ),
    )
}

/// A dark picture with the walker's box bright, so motion follows it.
pub fn paint(t: Us, y: &mut [u8]) {
    paint_size(t, y, usize::from(WIDTH), usize::from(HEIGHT));
}

fn paint_size(t: Us, y: &mut [u8], w: usize, h: usize) {
    y.fill(40);
    for (rect, val) in [(walker(t), 220u8), (distant_walker(t), 230u8)] {
        let Some(rect) = rect else {
            continue;
        };
        // Fractions in [0, 1]: the products are in range and truncation is the intent.
        let x0 = (rect.x * w as f32) as usize;
        let y0 = (rect.y * h as f32) as usize;
        let x1 = ((rect.x + rect.w) * w as f32) as usize;
        let y1 = ((rect.y + rect.h) * h as f32) as usize;
        for row in y0..y1.min(h) {
            let start = row.saturating_mul(w);
            if let Some(line) = y.get_mut(start.saturating_add(x0)..start.saturating_add(x1.min(w)))
            {
                line.fill(val);
            }
        }
    }
}
