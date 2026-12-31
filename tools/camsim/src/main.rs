//! Generate a small grayscale overlay for ffmpeg builds without drawtext.
use std::{
    env,
    io::{self, Write},
};
const DIGITS: [[u8; 5]; 10] = [
    [7, 5, 5, 5, 7],
    [2, 6, 2, 2, 7],
    [7, 1, 7, 4, 7],
    [7, 1, 7, 1, 7],
    [5, 5, 7, 1, 1],
    [7, 4, 7, 1, 7],
    [7, 4, 7, 5, 7],
    [7, 1, 1, 1, 1],
    [7, 5, 7, 5, 7],
    [7, 5, 7, 1, 7],
];
fn label(frame: u32, fps: u32) -> String {
    let ms = frame * 1000 / fps;
    format!(
        "{frame:06}  {:02}:{:02}.{:03}",
        ms / 60000,
        ms / 1000 % 60,
        ms % 1000
    )
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let fps: u32 = args.next().ok_or("supply fps")?.parse()?;
    let seconds: u32 = args.next().ok_or("supply seconds")?.parse()?;
    if fps == 0 || fps > 120 || seconds > 3600 {
        return Err("invalid overlay duration or rate".into());
    }
    let mut out = io::BufWriter::new(io::stdout().lock());
    for frame in 0..fps * seconds {
        let mut img = [16u8; 256 * 24];
        for (i, ch) in label(frame, fps).bytes().enumerate() {
            let rows = match ch {
                b'0'..=b'9' => DIGITS[(ch - b'0') as usize],
                b':' => [0, 2, 0, 2, 0],
                b'.' => [0, 0, 0, 0, 2],
                _ => [0; 5],
            };
            for (y, row) in rows.iter().enumerate() {
                for x in 0..3 {
                    if row & (4 >> x) != 0 {
                        for dy in 0..3 {
                            let start = (3 + y * 3 + dy) * 256 + 3 + i * 13 + x * 3;
                            img[start..start + 3].fill(235);
                        }
                    }
                }
            }
        }
        out.write_all(&img)?;
    }
    Ok(out.flush()?)
}
#[cfg(test)]
mod tests {
    #[test]
    fn clock() {
        assert_eq!(super::label(31, 20), "000031  00:01.550");
    }
}
