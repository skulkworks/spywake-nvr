//! The letterbox Linux makes on the processor (`linux/detect/letterbox.rs`) against the Mac's kernel, pixel by pixel.

use super::gpu::{LetterboxPass, read_bgra};
use super::processor_letterbox::letterbox;
use crate::Picture;
use crate::outputs::Letterbox;

/// A picture with something in it everywhere: smooth slopes, hard edges, and noise from a fixed seed.
fn busy(width: u16, height: u16, aspect: f32) -> Picture {
    let (w, h) = (usize::from(width), usize::from(height));
    let mut seed = 1u32;
    let mut noise = |most: u32| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 24) * most / 255
    };
    let mut plane = |rows: usize, low: u32, high: u32| -> Vec<u8> {
        (0..rows * w)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let slope = (x * 100 / w + y * 60 / rows) as u32;
                let edge = if (x / 24 + y / 16) % 3 == 0 { 40 } else { 0 };
                (low + slope + edge + noise(30)).min(high) as u8
            })
            .collect()
    };
    let y = plane(h, 10, 245);
    let uv = plane(h / 2, 16, 240);
    Picture::from_nv12(0, 0, width, height, aspect, y, uv).unwrap()
}

/// Every channel of every pixel within 2 levels of 255, and all but a few in a thousand within 1.
#[test]
fn the_processor_s_letterbox_is_the_kernel_s() {
    let wide = busy(640, 360, 16.0 / 9.0);
    let tile = busy(1920, 1080, 16.0 / 9.0)
        .crop(640, 220, 640, 640)
        .unwrap();
    for (name, picture, side) in [
        ("wide in 512", &wide, 512u32),
        ("wide in 576", &wide, 576),
        ("wide in 640", &wide, 640),
        ("tile in 576", &tile, 576),
        ("tall in 576", &busy(360, 640, 9.0 / 16.0), 576),
        ("4:3 in 512", &busy(640, 480, 4.0 / 3.0), 512),
        ("small in 576", &busy(320, 180, 16.0 / 9.0), 576),
    ] {
        let geometry = Letterbox::new(side, picture.aspect()).unwrap();
        let mut pass = LetterboxPass::new(side).unwrap();
        pass.run(picture, &geometry).unwrap();
        let kernel = read_bgra(pass.input());
        let mut ours = vec![];
        letterbox(picture, &geometry, &mut ours).unwrap();
        let pixels = (side * side) as usize;
        let mut off = [0usize; 256];
        for (i, bgra) in kernel.as_chunks::<4>().0.iter().enumerate() {
            for c in 0..3 {
                off[usize::from(bgra[2 - c].abs_diff(ours[c * pixels + i] as u8))] += 1;
            }
        }
        let largest = off.iter().rposition(|&n| n > 0).unwrap();
        let (one, more) = (off[1], off[2..].iter().sum::<usize>());
        let share = |n: usize| n as f64 / (3 * pixels) as f64;
        println!(
            "{name}: largest {largest}, one level off {:.4}, more {:.6}",
            share(one),
            share(more)
        );
        assert!(largest <= 2 && share(more) < 0.003, "{name}: {largest}");
    }
}
