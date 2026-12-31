//! Local footage given with `--clips DIR`, named in the results only as `clip-1`, `clip-2` and so on.
//!
//! The directory is searched to a depth of 4 for `.mp4`, `.m4v` and `.mov` files (symbolic links to directories are
//! not followed). Files are numbered in the order of their sorted paths. A file's role is `main` or `sub` when its
//! name ends in `main` or `sub` (`front_main.mp4`, `sub.mp4`) or a folder on its way down is named `main` or `sub`;
//! otherwise a file wider than 1280 pixels is `main` and any other `sub`. Nothing about a file but its number, role,
//! codec, resolution and duration leaves this module.

use crate::mp4;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// At most this many clips are used.
pub const MAX_CLIPS: usize = 40;
/// Directories deeper than this below `--clips` are not searched.
const MAX_DEPTH: usize = 4;
/// At most this many directory entries are looked at.
const MAX_ENTRIES: usize = 20_000;

/// What `results.json` says about one clip.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipEntry {
    /// `clip-1`, `clip-2`, ...
    pub name: String,
    /// `main` or `sub`.
    pub role: String,
    /// `h264` or `hevc`, or `null` when the file could not be read.
    pub codec: Option<String>,
    /// Coded width, or `null`.
    pub width: Option<u16>,
    /// Coded height, or `null`.
    pub height: Option<u16>,
    /// Duration in seconds, or `null`.
    pub duration_s: Option<f64>,
    /// `false` when the file is not an MP4 the bench can read (it is then not decoded).
    pub readable: bool,
    /// Why it is not readable: `codec not supported` (a format `VtDecoder` does not decode: only `avc1` and `hvc1`
    /// are) or `not a readable MP4`; `null` when readable. A fixed phrase, never the reader's message.
    pub reason: Option<String>,
}

/// A clip found under `--clips`: its anonymised entry and its path (which never leaves the process tree).
#[derive(Clone, Debug)]
pub struct Found {
    /// The entry written to the results.
    pub entry: ClipEntry,
    /// Where the file is.
    pub path: PathBuf,
}

/// The clips under `dir` and the number of directory entries that could not be read.
pub fn find(dir: &Path) -> (Vec<Found>, usize) {
    let mut files: Vec<(PathBuf, Option<&'static str>)> = Vec::new();
    let mut skipped = 0usize;
    let mut seen = 0usize;
    let mut stack = vec![(dir.to_path_buf(), folder_role(dir), 0usize)];
    while let Some((folder, role, depth)) = stack.pop() {
        let Ok(reader) = fs::read_dir(&folder) else {
            skipped += 1;
            continue;
        };
        for entry in reader {
            seen += 1;
            if seen > MAX_ENTRIES {
                break;
            }
            let Ok(entry) = entry else {
                skipped += 1;
                continue;
            };
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                skipped += 1;
                continue;
            };
            if kind.is_dir() {
                if depth < MAX_DEPTH {
                    stack.push((path.clone(), folder_role(&path).or(role), depth + 1));
                }
                continue;
            }
            // A link to a file is followed; a link to a directory is not.
            let is_file = kind.is_file()
                || (kind.is_symlink() && fs::metadata(&path).is_ok_and(|m| m.is_file()));
            if is_file && has_video_extension(&path) {
                files.push((path, role));
            }
        }
    }
    files.sort();
    files.truncate(MAX_CLIPS);
    let found = files
        .into_iter()
        .enumerate()
        .map(|(i, (path, folder))| {
            let read = mp4::info(&path);
            let reason = read.as_ref().err().map(|e| {
                if e.downcast_ref::<mp4::CodecNotSupported>().is_some() {
                    "codec not supported"
                } else {
                    "not a readable MP4"
                }
            });
            let info = read.ok();
            let role = name_role(&path).or(folder).unwrap_or(
                if info.as_ref().is_some_and(|v| v.width > 1280) {
                    "main"
                } else {
                    "sub"
                },
            );
            Found {
                entry: ClipEntry {
                    name: format!("clip-{}", i + 1),
                    role: role.to_string(),
                    codec: info.as_ref().map(|v| codec_name(v.codec).to_string()),
                    width: info.as_ref().map(|v| v.width),
                    height: info.as_ref().map(|v| v.height),
                    duration_s: info
                        .as_ref()
                        .map(|v| (v.duration_s * 1000.0).round() / 1000.0),
                    readable: info.is_some(),
                    reason: reason.map(String::from),
                },
                path,
            }
        })
        .collect();
    (found, skipped)
}

/// `h264` or `hevc`.
pub fn codec_name(codec: sw_media::Codec) -> &'static str {
    match codec {
        sw_media::Codec::H264 => "h264",
        sw_media::Codec::H265 => "hevc",
    }
}

fn has_video_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "mp4" | "m4v" | "mov"))
}

fn folder_role(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    ["main", "sub"].into_iter().find(|r| name == *r)
}

fn name_role(path: &Path) -> Option<&'static str> {
    let stem = path.file_stem()?.to_str()?.to_ascii_lowercase();
    ["main", "sub"].into_iter().find(|r| stem.ends_with(r))
}

/// Strings that must never appear in the results for these clips: every component of every clip's path below the
/// root it was found under, the root's own components, and the file stems.
pub fn private_strings(root: &Path, clips: &[Found]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |s: &str| {
        // Very short components ("a", "cam") would match ordinary JSON text; they cannot identify a place alone.
        // Components without a letter ("2026", "12-01") name no place or camera either.
        if s.chars().count() >= 4
            && s.chars().any(char::is_alphabetic)
            && !matches!(
                s,
                "main" | "sub" | "Users" | "Volumes" | "private" | "folders"
            )
        {
            out.push(s.to_string());
        }
    };
    for c in root.components() {
        add(&c.as_os_str().to_string_lossy());
    }
    for clip in clips {
        if let Ok(rel) = clip.path.strip_prefix(root) {
            for c in rel.components() {
                add(&c.as_os_str().to_string_lossy());
            }
        }
        if let Some(stem) = clip.path.file_stem() {
            add(&stem.to_string_lossy());
        }
    }
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_clips_in_path_order_with_roles_and_no_names() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Backyard-Camera-Archive");
        fs::create_dir_all(root.join("Driveway-Cam/main")).unwrap();
        fs::create_dir_all(root.join("Porch/deep/a/b/c/d")).unwrap();
        fs::write(
            root.join("Driveway-Cam/main/0001.mp4"),
            mp4::synthetic(b"avc1", 1920, 1080, &[5; 30], 15),
        )
        .unwrap();
        fs::write(
            root.join("Porch/front_sub.mov"),
            mp4::synthetic(b"hvc1", 704, 480, &[5; 15], 15),
        )
        .unwrap();
        fs::write(
            root.join("Porch/wide.m4v"),
            mp4::synthetic(b"avc1", 2560, 1440, &[5; 15], 15),
        )
        .unwrap();
        fs::write(root.join("Porch/broken.mp4"), b"nothing").unwrap();
        fs::write(root.join("Porch/notes.txt"), b"x").unwrap();
        fs::write(root.join("Porch/deep/a/b/c/d/too-deep.mp4"), b"x").unwrap();
        let (found, skipped) = find(&root);
        assert_eq!(skipped, 0);
        let entries: Vec<_> = found.iter().map(|f| f.entry.clone()).collect();
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].name, "clip-1");
        assert_eq!(
            (
                entries[0].role.as_str(),
                entries[0].width,
                entries[0].duration_s
            ),
            ("main", Some(1920), Some(2.0))
        );
        // Porch/broken.mp4, Porch/front_sub.mov, Porch/wide.m4v in sorted order.
        assert_eq!(
            (entries[1].readable, entries[1].role.as_str()),
            (false, "sub")
        );
        assert_eq!(
            (entries[2].codec.as_deref(), entries[2].role.as_str()),
            (Some("hevc"), "sub")
        );
        assert_eq!(entries[3].role, "main");
        let json = serde_json::to_string(&entries).unwrap();
        for private in private_strings(&root, &found) {
            assert!(!json.contains(&private), "{private} in {json}");
        }
        let private = private_strings(&root, &found);
        assert!(private.iter().any(|s| s == "Driveway-Cam"));
        assert!(private.iter().any(|s| s == "front_sub"));
        assert!(private.iter().any(|s| s == "Backyard-Camera-Archive"));
    }

    #[test]
    fn clips_the_decoder_cannot_take_are_unreadable_with_a_fixed_reason() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("a.mp4"),
            mp4::synthetic(b"avc3", 640, 360, &[5; 15], 15),
        )
        .unwrap();
        fs::write(
            dir.path().join("b.mp4"),
            mp4::synthetic(b"hev1", 640, 360, &[5; 15], 15),
        )
        .unwrap();
        fs::write(dir.path().join("c.mp4"), b"nothing").unwrap();
        fs::write(
            dir.path().join("d.mp4"),
            mp4::synthetic(b"avc1", 640, 360, &[5; 15], 15),
        )
        .unwrap();
        let (found, _) = find(dir.path());
        let got: Vec<(bool, Option<&str>)> = found
            .iter()
            .map(|f| (f.entry.readable, f.entry.reason.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                (false, Some("codec not supported")),
                (false, Some("codec not supported")),
                (false, Some("not a readable MP4")),
                (true, None),
            ]
        );
    }
}
