//! A small reader of POSIX ustar archives, for model packages: 512-byte headers, the
//! name and prefix fields, header checksums, and the two zero blocks at the end. Only regular files and directories
//! are accepted; links, devices, pax extended headers and GNU long-name headers are refused, as are absolute paths,
//! `..` components and more bytes than the caller allows in all. A directory's size must be 0, the padding after a
//! file's data zeros, and nothing but whole zero blocks may follow the end. `tools/models/publish.sh` writes these archives.
use std::io::{Read, Write};
use std::path::Path;

const BLOCK: usize = 512;

/// Why an archive was refused.
#[derive(Debug)]
pub enum UstarError {
    /// The archive breaks the format or one of the rules above.
    Refused(String),
    /// Reading the archive or writing what it holds failed.
    Io(std::io::Error),
}

impl std::fmt::Display for UstarError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UstarError::Refused(why) => write!(f, "the archive is refused: {why}"),
            UstarError::Io(e) => write!(f, "unpacking the archive: {e}"),
        }
    }
}

impl std::error::Error for UstarError {}

impl From<std::io::Error> for UstarError {
    fn from(e: std::io::Error) -> Self {
        UstarError::Io(e)
    }
}

fn refused(why: impl Into<String>) -> UstarError {
    UstarError::Refused(why.into())
}

/// What one header describes.
#[derive(Debug, PartialEq, Eq)]
enum Kind {
    File(u64),
    Dir,
}

/// Unpacks the ustar archive `archive` into the directory `into`, which must exist and be empty. Only these top-level
/// names may appear: `top`. Each entry's path is checked before anything is written; a refused archive may leave what
/// was written before the refusal, which the caller removes with `into`. Fails past `limit` file bytes in all.
pub fn unpack(archive: impl Read, into: &Path, top: &[&str], limit: u64) -> Result<(), UstarError> {
    let mut archive = archive;
    let mut header = [0u8; BLOCK];
    let mut total = 0u64;
    loop {
        if !read_block(&mut archive, &mut header)? {
            return Err(refused("it ends without the two zero blocks"));
        }
        if header.iter().all(|&b| b == 0) {
            if !read_block(&mut archive, &mut header)? || header.iter().any(|&b| b != 0) {
                return Err(refused("it ends with one zero block, not two"));
            }
            // Anything after the end is padding a writer may add to fill its record: whole zero blocks only.
            loop {
                match read_block(&mut archive, &mut header) {
                    Ok(false) => return Ok(()),
                    Ok(true) if header.iter().all(|&b| b == 0) => {}
                    Ok(true) | Err(UstarError::Refused(_)) => {
                        return Err(refused("it has data after its end"));
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        let (path, kind) = parse_header(&header)?;
        let parts = components(&path)?;
        let Some(first) = parts.first() else {
            // The archive's own root, `./`: nothing to make.
            if kind == Kind::Dir {
                continue;
            }
            return Err(refused(format!("a file has an empty path: {path:?}")));
        };
        if !top.contains(first) {
            return Err(refused(format!("unexpected entry {path:?}")));
        }
        let target = parts.iter().fold(into.to_owned(), |p, c| p.join(c));
        match kind {
            Kind::Dir => std::fs::create_dir_all(&target)?,
            Kind::File(size) => {
                total = total.saturating_add(size);
                if total > limit {
                    return Err(refused(format!("its files hold more than {limit} bytes")));
                }
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                // A second entry of one path is refused: the archive names each file once.
                let mut file = std::fs::File::create_new(&target).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        refused(format!("{path:?} appears twice"))
                    } else {
                        UstarError::Io(e)
                    }
                })?;
                let copied = std::io::copy(&mut (&mut archive).take(size), &mut file)?;
                if copied != size {
                    return Err(refused(format!("{path:?} is cut short")));
                }
                file.flush()?;
                // The file's data is padded to a whole block.
                let pad = (BLOCK as u64 - size % BLOCK as u64) % BLOCK as u64;
                let mut padding = [0u8; BLOCK];
                let padding = &mut padding[..pad as usize];
                archive
                    .read_exact(padding)
                    .map_err(|_| refused(format!("{path:?} is cut short")))?;
                if padding.iter().any(|&b| b != 0) {
                    return Err(refused(format!("{path:?} is padded with data, not zeros")));
                }
            }
        }
    }
}

/// Reads one whole block: `false` at a clean end before it, refused when the archive ends inside it.
fn read_block(archive: &mut impl Read, block: &mut [u8; BLOCK]) -> Result<bool, UstarError> {
    let mut filled = 0;
    while filled < BLOCK {
        let n = archive.read(&mut block[filled..])?;
        if n == 0 {
            if filled == 0 {
                return Ok(false);
            }
            return Err(refused("it ends inside a header"));
        }
        filled += n;
    }
    Ok(true)
}

/// The path (prefix and name joined) and the kind of one header, after its checksum and magic are checked.
fn parse_header(h: &[u8; BLOCK]) -> Result<(String, Kind), UstarError> {
    let stored =
        octal(&h[148..156]).ok_or_else(|| refused("a header's checksum field is not a number"))?;
    let sum: u64 = h
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            if (148..156).contains(&i) {
                u64::from(b' ')
            } else {
                u64::from(b)
            }
        })
        .sum();
    if sum != stored {
        return Err(refused("a header's checksum does not match"));
    }
    if &h[257..263] != b"ustar\0" || &h[263..265] != b"00" {
        return Err(refused("a header is not POSIX ustar"));
    }
    let size = octal(&h[124..136]).ok_or_else(|| refused("a header's size is not a number"))?;
    let kind = match h[156] {
        b'0' | 0 => Kind::File(size),
        // A directory holds no data: a size would hide data between headers.
        b'5' if size == 0 => Kind::Dir,
        b'5' => return Err(refused("a directory's header gives a size")),
        b'x' | b'g' => return Err(refused("pax extended headers are not accepted")),
        b'L' | b'K' => return Err(refused("GNU long-name headers are not accepted")),
        b'1' => return Err(refused("hard links are not accepted")),
        b'2' => return Err(refused("symbolic links are not accepted")),
        other => {
            return Err(refused(format!(
                "entry type {:?} is not a regular file or a directory",
                char::from(other)
            )));
        }
    };
    let name = field(&h[0..100])?;
    let prefix = field(&h[345..500])?;
    let path = if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    };
    Ok((path, kind))
}

/// A NUL-terminated (or full-width) text field.
fn field(bytes: &[u8]) -> Result<&str, UstarError> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).map_err(|_| refused("a path is not UTF-8"))
}

/// An octal number field: optional leading spaces, digits, then NUL or spaces. The base-256 form (high bit set) is
/// not accepted: no package needs it.
fn octal(bytes: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(bytes).ok()?;
    let digits = text.trim_matches(|c| c == ' ' || c == '\0');
    if digits.is_empty() || !digits.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return None;
    }
    u64::from_str_radix(digits, 8).ok()
}

/// A relative path's components: `.` and a trailing `/` are dropped; an absolute path, a `..` component, an empty
/// component in the middle and a backslash are refused.
fn components(path: &str) -> Result<Vec<&str>, UstarError> {
    if path.starts_with('/') {
        return Err(refused(format!("{path:?} is an absolute path")));
    }
    if path.contains('\\') {
        return Err(refused(format!("{path:?} holds a backslash")));
    }
    let trimmed = path.strip_suffix('/').unwrap_or(path);
    let mut parts = vec![];
    for part in trimmed.split('/') {
        match part {
            "." => {}
            ".." => return Err(refused(format!("{path:?} holds a '..' component"))),
            "" if !trimmed.is_empty() => {
                return Err(refused(format!("{path:?} holds an empty component")));
            }
            "" => {}
            part => parts.push(part),
        }
    }
    Ok(parts)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A ustar header written by hand: `kind` is the type flag, `size` the file's length.
    pub(crate) fn header(name: &str, prefix: &str, kind: u8, size: u64) -> [u8; BLOCK] {
        let mut h = [0u8; BLOCK];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..108].copy_from_slice(b"0000644\0");
        h[108..116].copy_from_slice(b"0000000\0");
        h[116..124].copy_from_slice(b"0000000\0");
        h[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
        h[136..148].copy_from_slice(b"00000000000\0");
        h[156] = kind;
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        h[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
        seal(&mut h);
        h
    }

    /// Writes a header's checksum.
    pub(crate) fn seal(h: &mut [u8; BLOCK]) {
        h[148..156].copy_from_slice(b"        ");
        let sum: u64 = h.iter().map(|&b| u64::from(b)).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    }

    /// An archive of these entries, written by hand: `(path, Some(bytes))` for a file, `(path, None)` for a directory.
    pub(crate) fn archive(entries: &[(&str, Option<&[u8]>)]) -> Vec<u8> {
        let mut out = vec![];
        for (path, data) in entries {
            let (prefix, name) = match path.len() > 100 {
                true => path.rsplit_once('/').unwrap(),
                false => ("", *path),
            };
            match data {
                Some(data) => {
                    out.extend(header(name, prefix, b'0', data.len() as u64));
                    out.extend(*data);
                    out.resize(out.len().div_ceil(BLOCK) * BLOCK, 0);
                }
                None => out.extend(header(name, prefix, b'5', 0)),
            }
        }
        out.extend([0u8; 2 * BLOCK]);
        out
    }

    const TOP: [&str; 3] = ["manifest.json", "classes.toml", "model.mlmodelc"];

    fn unpack_into(bytes: &[u8], limit: u64) -> (tempfile::TempDir, Result<(), UstarError>) {
        let dir = tempfile::tempdir().unwrap();
        let result = unpack(bytes, dir.path(), &TOP, limit);
        (dir, result)
    }

    fn refuses(bytes: &[u8], says: &str) {
        match unpack_into(bytes, 1 << 20).1 {
            Ok(()) => panic!("unpacked; expected a refusal saying {says:?}"),
            Err(e) => assert!(e.to_string().contains(says), "{says}: {e}"),
        }
    }

    #[test]
    fn a_hand_made_archive_unpacks_with_a_prefix_path() {
        let long = format!("model.mlmodelc/{}/weight.bin", "d".repeat(90));
        let bytes = archive(&[
            ("classes.toml", Some(b"c")),
            ("model.mlmodelc/", None),
            ("model.mlmodelc/weights/", None),
            ("model.mlmodelc/weights/weight.bin", Some(&[7u8; 700])),
            (&long, Some(b"deep")),
            ("manifest.json", Some(b"")),
        ]);
        let (dir, result) = unpack_into(&bytes, 1 << 20);
        result.unwrap();
        let p = dir.path();
        assert_eq!(std::fs::read(p.join("classes.toml")).unwrap(), b"c");
        assert_eq!(
            std::fs::read(p.join("model.mlmodelc/weights/weight.bin")).unwrap(),
            [7u8; 700]
        );
        assert_eq!(std::fs::read(p.join(&long)).unwrap(), b"deep");
        assert_eq!(std::fs::read(p.join("manifest.json")).unwrap(), b"");
    }

    #[test]
    fn links_special_entries_and_extension_headers_are_refused() {
        for (kind, says) in [
            (b'2', "symbolic links"),
            (b'1', "hard links"),
            (b'x', "pax"),
            (b'g', "pax"),
            (b'L', "GNU long-name"),
            (b'K', "GNU long-name"),
            (b'3', "not a regular file"),
            (b'6', "not a regular file"),
        ] {
            let mut bytes = header("model.mlmodelc/x", "", kind, 0).to_vec();
            bytes.extend([0u8; 2 * BLOCK]);
            refuses(&bytes, says);
        }
    }

    #[test]
    fn paths_that_leave_the_directory_are_refused() {
        refuses(&archive(&[("../x", Some(b"x"))]), "'..'");
        refuses(&archive(&[("model.mlmodelc/../../x", Some(b"x"))]), "'..'");
        refuses(&archive(&[("/etc/x", Some(b"x"))]), "absolute");
        refuses(
            &archive(&[("model.mlmodelc//x", Some(b"x"))]),
            "empty component",
        );
        // `..` reached through the prefix field.
        let mut through_prefix = header("x", "model.mlmodelc/../..", b'0', 1).to_vec();
        through_prefix.extend(b"x");
        through_prefix.resize(2 * BLOCK, 0);
        through_prefix.extend([0u8; 2 * BLOCK]);
        refuses(&through_prefix, "'..'");
        refuses(&archive(&[("other.txt", Some(b"x"))]), "unexpected entry");
        refuses(
            &archive(&[("classes.toml", Some(b"x")), ("classes.toml", Some(b"y"))]),
            "twice",
        );
    }

    #[test]
    fn a_damaged_or_short_archive_is_refused() {
        let good = archive(&[("classes.toml", Some(b"abc"))]);
        let mut bad = good.clone();
        bad[0] = b'C';
        refuses(&bad, "checksum");
        let mut gnu = good.clone();
        gnu[257..265].copy_from_slice(b"ustar  \0");
        seal((&mut gnu[..BLOCK]).try_into().unwrap());
        refuses(&gnu, "not POSIX ustar");
        refuses(&good[..BLOCK + 2], "cut short");
        refuses(&good[..good.len() - BLOCK], "one zero block");
        refuses(&good[..2 * BLOCK], "without the two zero blocks");
        let mut trailing = good.clone();
        trailing.extend(b"junk");
        refuses(&trailing, "after its end");
        // Zeros after the end that are not a whole block, and a nonzero block after zero ones.
        let mut partial = good.clone();
        partial.extend([0u8; 20]);
        refuses(&partial, "after its end");
        let mut late = good.clone();
        late.extend([0u8; BLOCK]);
        late.extend([1u8; BLOCK]);
        refuses(&late, "after its end");
        // Data hidden in a file's padding.
        let mut hidden = good.clone();
        hidden[BLOCK + 3] = b'!';
        refuses(&hidden, "padded with data");
        let mut padded = good;
        padded.extend([0u8; 20 * BLOCK]);
        unpack_into(&padded, 1 << 20).1.unwrap();
    }

    /// A directory's header with a size, its data hidden between the headers, is refused.
    #[test]
    fn a_directory_with_a_size_is_refused() {
        let mut bytes = header("model.mlmodelc/", "", b'5', 512).to_vec();
        bytes.extend([7u8; BLOCK]);
        bytes.extend(archive(&[("classes.toml", Some(b"c"))]));
        refuses(&bytes, "directory's header gives a size");
    }

    #[test]
    fn more_bytes_than_the_limit_are_refused() {
        let bytes = archive(&[
            ("classes.toml", Some(&[1u8; 600])),
            ("manifest.json", Some(&[1u8; 600])),
        ]);
        unpack_into(&bytes, 1200).1.unwrap();
        let (_, result) = unpack_into(&bytes, 1199);
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("more than 1199 bytes")
        );
    }

    /// Archives the system's `bsdtar` writes with `publish.sh`'s options (`--format ustar`, an mtree spec giving owner
    /// and times 0, no extended attributes) unpack to the same bytes; a link in such an archive is refused.
    #[test]
    fn archives_from_the_system_bsdtar_unpack() {
        let work = tempfile::tempdir().unwrap();
        let p = work.path();
        let long_dir = "d".repeat(99);
        std::fs::create_dir_all(p.join(format!("pkg/model.mlmodelc/{long_dir}"))).unwrap();
        std::fs::write(p.join("pkg/classes.toml"), "[labels]\n").unwrap();
        std::fs::write(p.join("pkg/manifest.json"), "{}").unwrap();
        std::fs::write(
            p.join(format!("pkg/model.mlmodelc/{long_dir}/w.bin")),
            vec![3u8; 1500],
        )
        .unwrap();
        let spec = format!(
            "#mtree\n/set uid=0 gid=0 uname= gname= time=0.0\nclasses.toml type=file mode=0644 contents=pkg/classes.toml\nmanifest.json type=file mode=0644 contents=pkg/manifest.json\nmodel.mlmodelc type=dir mode=0755\nmodel.mlmodelc/{long_dir} type=dir mode=0755\nmodel.mlmodelc/{long_dir}/w.bin type=file mode=0644 contents=pkg/model.mlmodelc/{long_dir}/w.bin\n"
        );
        std::fs::write(p.join("spec"), spec).unwrap();
        let tar = |spec: &str, out: &str| {
            let status = std::process::Command::new("bsdtar")
                .current_dir(p)
                .env("COPYFILE_DISABLE", "1")
                .args([
                    "-cf",
                    out,
                    "--format",
                    "ustar",
                    "--no-xattrs",
                    "--no-mac-metadata",
                    "--no-acls",
                    "--no-fflags",
                ])
                .arg(format!("@{spec}"))
                .status()
                .unwrap();
            assert!(status.success());
            std::fs::read(p.join(out)).unwrap()
        };
        let bytes = tar("spec", "out.tar");
        let (dir, result) = unpack_into(&bytes, 1 << 20);
        result.unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("manifest.json")).unwrap(),
            b"{}"
        );
        assert_eq!(
            std::fs::read(dir.path().join(format!("model.mlmodelc/{long_dir}/w.bin"))).unwrap(),
            vec![3u8; 1500]
        );
        std::fs::write(
            p.join("linked"),
            "#mtree\n/set uid=0 gid=0 uname= gname= time=0.0\nmodel.mlmodelc type=dir mode=0755\nmodel.mlmodelc/x type=link link=/etc/passwd\n",
        )
        .unwrap();
        refuses(&tar("linked", "linked.tar"), "symbolic links");
    }
}
