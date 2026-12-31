//! The public COCO images as 640×360 analysis pictures, made as the picture measurements make them: each JPEG decoded
//! by ImageIO, centre-cropped to 16:9 and scaled by CoreGraphics, then converted to video-range BT.601 NV12. [`whole`]
//! gives a picture at its own size instead, for scoring against its labels.

use anyhow::{Context, Result, ensure};
use cidre::{arc, cf, cg};
use std::path::{Path, PathBuf};
use sw_vision::Picture;

const W: usize = 640;
const H: usize = 360;

/// The first `count` JPEGs of `dir` by name.
pub fn list(dir: &Path, count: usize) -> Result<Vec<PathBuf>> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .context("cannot read the image fixtures")?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("jpg")))
        .collect();
    paths.sort();
    paths.truncate(count);
    ensure!(!paths.is_empty(), "no JPEG fixtures");
    Ok(paths)
}

/// Every image of `paths` as a picture.
pub fn pictures(paths: &[PathBuf]) -> Result<Vec<Picture>> {
    paths.iter().map(|p| picture(p)).collect()
}

fn picture(path: &Path) -> Result<Picture> {
    let image = open(path)?;
    let (w, h) = (image.width() as f64, image.height() as f64);
    let s = (W as f64 / w).max(H as f64 / h);
    let space = srgb()?;
    let rgbx = draw(&image, &space, (W, H), (w * s, h * s))?;
    nv12(&rgbx, W, (W, H))
}

/// The image at its own size, cropped to even sides, in its own RGB colour space (sRGB for a grey one): as sw-vision's
/// agreement test makes its pictures.
pub fn whole(path: &Path) -> Result<Picture> {
    let image = open(path)?;
    let (w, h) = (image.width(), image.height());
    ensure!(w > 1 && h > 1, "an image less than two pixels across");
    let space = match image.color_space() {
        Some(s) if s.model() == cg::ColorSpaceModel::Rgb => s.retained(),
        _ => srgb()?,
    };
    let rgbx = draw(&image, &space, (w, h), (w as f64, h as f64))?;
    nv12(&rgbx, w, (w & !1, h & !1))
}

fn srgb() -> Result<arc::R<cg::ColorSpace>> {
    cg::ColorSpace::with_name(cg::color_space::names::srgb()).context("no sRGB colour space")
}

fn open(path: &Path) -> Result<arc::R<cg::Image>> {
    let url = cf::Url::with_file_path(path).context("bad image path")?;
    let source = cg::ImageSrc::with_url(&url, None).context("cannot open an image")?;
    let image = source.image_at(0, None).context("cannot decode an image")?;
    ensure!(image.width() > 0 && image.height() > 0, "empty image");
    Ok(image)
}

/// `image` drawn `drawn` pixels in size, centred on a `side`-pixel canvas, as RGBX rows.
fn draw(
    image: &cg::Image,
    space: &cg::ColorSpace,
    side: (usize, usize),
    drawn: (f64, f64),
) -> Result<Vec<u8>> {
    let (w, h) = side;
    let mut out = vec![0u8; w * h * 4];
    {
        let mut ctx = cg::Context::new_bitmap(
            out.as_mut_ptr().cast(),
            w,
            h,
            8,
            w * 4,
            space,
            cg::BitmapInfo::with_alpha(cg::ImageAlphaInfo::NoneSkipLast),
        )
        .context("cannot make a bitmap context")?;
        ctx.set_interpolation_quality(cg::InterpolationQuality::High);
        let (dw, dh) = drawn;
        ctx.draw_image(
            cg::Rect::new((w as f64 - dw) / 2.0, (h as f64 - dh) / 2.0, dw, dh),
            image,
        );
        // The context writes into `out` only while it lives; it ends here.
    }
    Ok(out)
}

/// The top-left `size` (even sides) of RGBX rows `row` pixels wide, to NV12: BT.601 video range, chroma from each 2×2
/// block's mean.
fn nv12(rgbx: &[u8], row: usize, size: (usize, usize)) -> Result<Picture> {
    let (w, h) = size;
    let px = |x: usize, y: usize| {
        let at = (y * row + x) * 4;
        [
            f64::from(rgbx[at]),
            f64::from(rgbx[at + 1]),
            f64::from(rgbx[at + 2]),
        ]
    };
    let byte = |v: f64| v.round().clamp(0.0, 255.0) as u8;
    let mut luma = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let [r, g, b] = px(x, y);
            luma.push(byte(16.0 + (65.481 * r + 128.553 * g + 24.966 * b) / 255.0));
        }
    }
    let mut uv = Vec::with_capacity(w * h / 2);
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let mut sum = [0.0; 3];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                for (s, v) in sum.iter_mut().zip(px(x + dx, y + dy)) {
                    *s += v / 4.0;
                }
            }
            let [r, g, b] = sum;
            uv.push(byte(128.0 + (-37.797 * r - 74.203 * g + 112.0 * b) / 255.0));
            uv.push(byte(128.0 + (112.0 * r - 93.786 * g - 18.214 * b) / 255.0));
        }
    }
    Ok(Picture::from_nv12(
        0,
        0,
        u16::try_from(w)?,
        u16::try_from(h)?,
        w as f32 / h as f32,
        luma,
        uv,
    )?)
}
