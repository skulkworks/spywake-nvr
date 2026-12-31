//! Moving the image packs to another directory.
//!
//! A move runs with the server stopped, in four steps, and only the third ends in the switch:
//!
//! 1. [`AnalysisStore::unsound_packs`] surveys the current directory, reading only: a pack missing or shorter than its
//!    committed length stops the move before anything is written (the move never repairs).
//! 2. [`AnalysisStore::stage_move`] claims the destination: it must be empty (or missing, and is then made, one level
//!    under an existing parent), or hold this store's move record naming the same source, left by an earlier attempt of
//!    this move. The record is written first, so everything in the directory after it is the move's own.
//! 3. [`AnalysisStore::copy_images`] copies every pack into a new file created exclusively (never into an existing
//!    file, so a file that was there, or a hard link to the source, is never written through), reads it back, and
//!    renames it into place; then the store's marker, last, while the location's stamp and the move record are still
//!    there. The caller commits the configuration's change after it: that commit is the switch.
//! 4. [`AnalysisStore::remove_images_from`], run on the store opened at the new directory, deletes in the old one only
//!    the packs the store's `packs` table lists, each only while the old directory still holds the store's marker, then
//!    the marker, last, and then the move record. Run again after an interruption, it finishes the job.
//!
//! A move stopped before the switch leaves the old directory whole and in use; one stopped after it leaves the old
//! copies and the move record, by which a rerun of the same command finds them ([`AnalysisStore::staged_move`]).
use crate::packs::{
    create_below, remove_empty_pack_parents, resolve_pack_path, try_resolve_pack_path,
};
use crate::volume::{
    LocationStamp, MARKER, MARKER_TEMP, holds, read_marker, stamp_holds, store_id,
};
use crate::{AnalysisStore, StoreError};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

/// The move record in a destination directory: the store's ID and the source directory, written before anything else.
pub const MOVE_RECORD: &str = ".sw-images-move";
/// The move record while it is written: renamed to [`MOVE_RECORD`] once whole, so a destination holds a whole record or
/// none. One left by an interrupted claim counts as nothing.
const MOVE_RECORD_TEMP: &str = ".sw-images-move.tmp";

/// The suffix of a copy's name while it is written, beside its final name.
const COPYING: &str = ".sw-copy";

/// A move record ([`AnalysisStore::move_record`]): where the move came from, and the storage location it was made for,
/// whose ID a retry of the move reuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveRecord {
    /// The source image directory.
    pub source: PathBuf,
    /// The `images` storage location the destination is registered as, when the move named one.
    pub location: Option<String>,
}

/// What [`AnalysisStore::copy_images`] copied.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImageCopy {
    /// Packs copied.
    pub packs: u64,
    /// Bytes copied.
    pub bytes: u64,
}

/// What [`AnalysisStore::remove_images_from`] deleted, and what it left.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImageCleanup {
    /// Pack files deleted.
    pub packs: u64,
    /// Entries left directly in the old directory (files the store did not write, or a removed camera's pictures
    /// still to delete), which the owner may remove.
    pub left: u64,
}

/// A pack the store lists that its image directory does not hold whole ([`AnalysisStore::unsound_packs`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsoundPack {
    /// The pack's path, relative to the image directory.
    pub path: String,
    /// Missing (`true`), or there but shorter than its committed length (`false`).
    pub missing: bool,
}

fn refused(why: &'static str) -> StoreError {
    StoreError::InvalidInput(why)
}

impl AnalysisStore {
    /// The store's packs that its image directory does not hold whole, in id order, reading only: nothing is repaired.
    pub fn unsound_packs(&self) -> Result<Vec<UnsoundPack>, StoreError> {
        let find = |path: &str| try_resolve_pack_path(&self.image_root, path);
        unsound(pack_rows(&self.conn, "packs")?, find)
    }

    /// Whether the image directory holds this store's marker now, reading only.
    pub fn images_marked(&self) -> Result<bool, StoreError> {
        Ok(holds(&self.image_root, &store_id(&self.conn)?))
    }

    /// The source directory a move into `dir` recorded, when `dir` holds this store's move record.
    pub fn staged_move(&self, dir: &Path) -> Result<Option<PathBuf>, StoreError> {
        Ok(self.move_record(dir)?.map(|r| r.source))
    }

    /// Removes this store's move record from `dir`, when it holds one, and nothing else: for a record that no cleanup
    /// may act on (one naming the directory in use as its source). `true` when a record went.
    pub fn drop_move_record(&self, dir: &Path) -> Result<bool, StoreError> {
        if self.move_record(dir)?.is_none() {
            return Ok(false);
        }
        fs::remove_file(dir.join(MOVE_RECORD))?;
        sync_dir(dir)?;
        Ok(true)
    }

    /// This store's move record in `dir`, when it holds one.
    pub fn move_record(&self, dir: &Path) -> Result<Option<MoveRecord>, StoreError> {
        let id = store_id(&self.conn)?;
        Ok(read_record(dir).and_then(|(store, record)| (store == id).then_some(record)))
    }

    /// Claims `to` for a move of this store's pictures out of its image directory: `to` must be an empty directory, or
    /// missing (it is then made, one level, under an existing parent), or already hold this store's move record naming
    /// the image directory (an earlier attempt of this move). The record is written first, created exclusively, and
    /// synced. Refuses anything else, and the image directory itself.
    pub fn stage_move(&self, to: &Path, location: Option<&str>) -> Result<(), StoreError> {
        let from = self.image_root.clone();
        match fs::create_dir(to) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(refused(
                    "the folder that holds the new image directory does not exist",
                ));
            }
            Err(e) => return Err(e.into()),
        }
        if !fs::metadata(to).is_ok_and(|m| m.is_dir()) {
            return Err(refused("the new image directory is not a directory"));
        }
        if same_directory(&from, to) {
            return Err(refused(
                "the new image directory is the image directory itself",
            ));
        }
        if let Some(MoveRecord { source, .. }) = self.move_record(to)? {
            return if source == from {
                Ok(())
            } else {
                Err(refused(
                    "the new image directory holds an unfinished move from another directory",
                ))
            };
        }
        // A record left half written by an interrupted claim is nothing: the directory is claimed again.
        let others = fs::read_dir(to)?
            .filter(|e| {
                e.as_ref()
                    .map_or(true, |e| e.file_name() != MOVE_RECORD_TEMP)
            })
            .count();
        if others > 0 {
            return Err(refused(
                "the new image directory is not empty: give an empty or a new directory",
            ));
        }
        let id = store_id(&self.conn)?;
        let temp = to.join(MOVE_RECORD_TEMP);
        match fs::remove_file(&temp) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        write!(file, "store {id}\nsource {}\n", from.display())?;
        if let Some(location) = location {
            writeln!(file, "location {location}")?;
        }
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, to.join(MOVE_RECORD))?;
        sync_dir(to)
    }

    /// Copies the store's pictures into `to`, claimed by [`AnalysisStore::stage_move`] (`to_stamp`: the location's
    /// stamp, `None` for the data directory's folder). Every pack goes into a new file created exclusively beside its
    /// final name, is synced, read back against its source, and renamed into place; the folders are made one at a time
    /// below `to` and synced; the store's marker goes last, renamed into place only while `to` still holds the move
    /// record and, for a location, its stamp with its tag.
    ///
    /// Fails, writing nothing, unless the image directory holds the store's marker (or the store has no pictures, as on
    /// a new installation: then only the marker is written), and unless `to` holds this store's move record naming the
    /// image directory, its stamp, and no other store's marker; fails part way, with no marker in `to`, when a pack
    /// cannot be read whole or a copy does not read back the same. The store keeps using its own directory either way.
    pub fn copy_images(
        &mut self,
        to: &Path,
        to_stamp: Option<&LocationStamp>,
    ) -> Result<ImageCopy, StoreError> {
        let id = store_id(&self.conn)?;
        if !holds(&self.image_root, &id) && self.holds_pictures()? {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        let from = self.image_root.clone();
        let claimed =
            || read_record(to).is_some_and(|(store, record)| store == id && record.source == from);
        if !claimed() {
            return Err(refused(
                "the new image directory was not claimed for this move",
            ));
        }
        if !stamp_holds(to, to_stamp) {
            return Err(refused(
                "the new image directory does not hold its storage location's stamp",
            ));
        }
        if read_marker(to).is_some_and(|found| found != id) {
            return Err(refused(
                "the new image directory holds another analysis store's pictures",
            ));
        }
        let mut copied = ImageCopy::default();
        let mut dirs = std::collections::BTreeSet::new();
        for (path, bytes) in pack_rows(&self.conn, "packs")? {
            let src = resolve_pack_path(&self.image_root, &path)?;
            create_below(to, Path::new(&path).parent())?;
            let dst = resolve_pack_path(to, &path)?;
            copy_checked(&src, &dst, bytes)?;
            let mut dir = dst.parent();
            while let Some(d) = dir {
                if d == to || !dirs.insert(d.to_path_buf()) {
                    break;
                }
                dir = d.parent();
            }
            copied.packs += 1;
            copied.bytes = copied.bytes.saturating_add(bytes);
            #[cfg(test)]
            if let Some(seam) = self.seam.as_mut() {
                seam(crate::store::Seam::Copied, to);
            }
        }
        for dir in dirs.iter().rev() {
            sync_dir(dir)?;
        }
        write_marker(to, &id, &|| claimed() && stamp_holds(to, to_stamp))?;
        Ok(copied)
    }

    /// What [`AnalysisStore::mark_in_place`] would find in `dir`, read only, so the move refuses before it changes
    /// anything: `true` when `dir` holds the store's marker, `false` when the marker can be published there (the store
    /// holds no pictures and `dir` no marker), [`StoreError::ImageVolumeAway`] otherwise.
    pub fn check_in_place(&mut self, dir: &Path) -> Result<bool, StoreError> {
        let id = store_id(&self.conn)?;
        if holds(dir, &id) {
            return Ok(true);
        }
        if self.holds_pictures()? || read_marker(dir).is_some() {
            return Err(StoreError::ImageVolumeAway(dir.to_path_buf()));
        }
        Ok(false)
    }

    /// For a move that keeps the pictures where they are (`dir`, the new location's directory, is the image directory
    /// itself once resolved): the directory must hold the store's marker. A store that holds no pictures at all gets it
    /// published here, as a copying move publishes it: after the location's stamp (`stamp`, which must hold its tag),
    /// the marker last, renamed into place only while the stamp still holds. Fails with
    /// [`StoreError::ImageVolumeAway`], writing nothing, when the directory lacks the marker of a store that holds
    /// pictures, or holds another store's.
    pub fn mark_in_place(
        &mut self,
        dir: &Path,
        stamp: Option<&LocationStamp>,
    ) -> Result<(), StoreError> {
        let id = store_id(&self.conn)?;
        if self.check_in_place(dir)? {
            return Ok(());
        }
        if !stamp_holds(dir, stamp) {
            return Err(refused(
                "the new image directory does not hold its storage location's stamp",
            ));
        }
        write_marker(dir, &id, &|| stamp_holds(dir, stamp))
    }

    /// After a move's switch, run on the store opened at its new image directory: deletes in `from` only the packs the
    /// store's `packs` table lists, each only while `from` still holds the store's marker (read again before each
    /// unlink), the pack folders that leaves empty, then the marker, last; then removes the move record from the new
    /// directory. When `from` holds no marker and none of the listed packs, an earlier run finished there, and only
    /// the record goes. Run again after an interruption, it carries on where it stopped.
    ///
    /// Deletes nothing unless the new directory holds the store's marker and every pack whole, and `from` is another
    /// directory; when `from` holds another store's marker, or no marker but some of the listed packs (a drive away, a
    /// marker lost), it deletes nothing and keeps the record.
    pub fn remove_images_from(&mut self, from: &Path) -> Result<ImageCleanup, StoreError> {
        let id = store_id(&self.conn)?;
        if !holds(&self.image_root, &id) {
            return Err(StoreError::ImageVolumeAway(self.image_root.clone()));
        }
        if !self.unsound_packs()?.is_empty() {
            return Err(refused(
                "the image directory does not hold every picture; the old copies are kept",
            ));
        }
        if same_directory(&self.image_root, from) {
            return Err(refused(
                "the old image directory is the image directory itself",
            ));
        }
        let packs = pack_rows(&self.conn, "packs")?;
        let mut cleanup = ImageCleanup::default();
        match read_marker(from) {
            Some(found) if found != id => {
                return Err(refused(
                    "the old image directory holds another analysis store's marker; nothing was deleted there",
                ));
            }
            Some(_) => {
                for (path, _) in &packs {
                    let Some(abs) = try_resolve_pack_path(from, path)? else {
                        continue;
                    };
                    if !fs::symlink_metadata(&abs).is_ok_and(|m| m.is_file()) {
                        continue;
                    }
                    if !holds(from, &id) {
                        return Err(StoreError::ImageVolumeAway(from.to_path_buf()));
                    }
                    fs::remove_file(&abs)?;
                    cleanup.packs += 1;
                    remove_empty_pack_parents(from, &abs);
                    #[cfg(test)]
                    if let Some(seam) = self.seam.as_mut() {
                        seam(crate::store::Seam::Removed, from);
                    }
                }
                for kind in ["preview", "snapshot"] {
                    let _ = fs::remove_dir(from.join(kind));
                }
                if !holds(from, &id) {
                    return Err(StoreError::ImageVolumeAway(from.to_path_buf()));
                }
                fs::remove_file(from.join(MARKER))?;
                sync_dir(from)?;
            }
            None => {
                // An old directory that is not there (its drive away, a link to it dangling) has not been cleaned
                // up: the record stays for a rerun once it is back.
                if !fs::metadata(from).is_ok_and(|m| m.is_dir()) {
                    return Err(StoreError::ImageVolumeAway(from.to_path_buf()));
                }
                let left_behind = packs.iter().any(|(path, _)| {
                    try_resolve_pack_path(from, path)
                        .ok()
                        .flatten()
                        .is_some_and(|abs| fs::symlink_metadata(abs).is_ok_and(|m| m.is_file()))
                });
                if left_behind {
                    return Err(StoreError::ImageVolumeAway(from.to_path_buf()));
                }
            }
        }
        cleanup.left = fs::read_dir(from).map_or(0, |entries| entries.count() as u64);
        match fs::remove_file(self.image_root.join(MOVE_RECORD)) {
            Ok(()) => sync_dir(&self.image_root)?,
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(cleanup)
    }
}

/// The path and committed length of every pack in `table`, in id order.
pub(crate) fn pack_rows(
    conn: &rusqlite::Connection,
    table: &str,
) -> Result<Vec<(String, u64)>, StoreError> {
    let mut stmt = conn.prepare(&format!("SELECT path, bytes FROM {table} ORDER BY id"))?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            u64::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
        ))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The packs of `rows` whose file, where `find` gives it, is missing or shorter than its committed length.
pub(crate) fn unsound(
    rows: Vec<(String, u64)>,
    find: impl Fn(&str) -> Result<Option<PathBuf>, StoreError>,
) -> Result<Vec<UnsoundPack>, StoreError> {
    let mut out = Vec::new();
    for (path, bytes) in rows {
        let len = find(&path)?
            .and_then(|abs| fs::symlink_metadata(abs).ok())
            .filter(fs::Metadata::is_file)
            .map(|m| m.len());
        if len.is_none_or(|len| len < bytes) {
            let missing = len.is_none();
            out.push(UnsoundPack { path, missing });
        }
    }
    Ok(out)
}

/// The store ID and the source directory a move record in `dir` holds; `None` when there is none, or it is not a
/// regular file of that form.
fn read_record(dir: &Path) -> Option<(String, MoveRecord)> {
    let path = dir.join(MOVE_RECORD);
    if !fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    File::open(&path)
        .ok()?
        .take(16 * 1024)
        .read_to_string(&mut text)
        .ok()?;
    let mut lines = text.lines();
    let store = lines.next()?.strip_prefix("store ")?.to_owned();
    let source = PathBuf::from(lines.next()?.strip_prefix("source ")?);
    let location = match lines.next() {
        Some(line) => Some(line.strip_prefix("location ")?.to_owned()),
        None => None,
    };
    Some((store, MoveRecord { source, location }))
}

/// Whether `a` and `b` are the same directory (followed through links, as the store's own root may be one).
fn same_directory(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (fs::metadata(a), fs::metadata(b)) {
            (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        fs::canonicalize(a)
            .ok()
            .is_some_and(|x| fs::canonicalize(b).ok() == Some(x))
    }
}

/// Copies the first `bytes` bytes of `src` into a new file beside `dst`, created exclusively (a stray one an earlier
/// attempt of the move left in the directory it claimed is removed first), syncs it, reads it back (it must be exactly
/// those bytes), and renames it to `dst`, replacing what an earlier attempt left there. No existing file is ever
/// opened for writing, so a hard link to the source is never written through.
pub(crate) fn copy_checked(src: &Path, dst: &Path, bytes: u64) -> Result<(), StoreError> {
    let short = || {
        StoreError::Io(std::io::Error::new(
            ErrorKind::UnexpectedEof,
            format!("{} is shorter than its stored pictures", src.display()),
        ))
    };
    let mut input = File::open(src)?;
    if input.metadata()?.len() < bytes {
        return Err(short());
    }
    let mut temp_name = dst.as_os_str().to_owned();
    temp_name.push(COPYING);
    let temp = PathBuf::from(temp_name);
    match fs::remove_file(&temp) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let written = (|| -> Result<(), StoreError> {
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        let mut hash = Sha256::new();
        let mut left = bytes;
        let mut buf = vec![0u8; 1 << 20];
        while left > 0 {
            let want = usize::try_from(left.min(buf.len() as u64)).unwrap_or(buf.len());
            let n = input.read(&mut buf[..want])?;
            if n == 0 {
                return Err(short());
            }
            hash.update(&buf[..n]);
            output.write_all(&buf[..n])?;
            left -= n as u64;
        }
        output.sync_all()?;
        drop(output);
        let mut copy = File::open(&temp)?;
        if copy.metadata()?.len() != bytes {
            return Err(StoreError::Io(std::io::Error::other(format!(
                "the copy {} does not have the length written",
                dst.display()
            ))));
        }
        let mut check = Sha256::new();
        loop {
            let n = copy.read(&mut buf)?;
            if n == 0 {
                break;
            }
            check.update(&buf[..n]);
        }
        if check.finalize() != hash.finalize() {
            return Err(StoreError::Io(std::io::Error::other(format!(
                "the copy {} does not read back as written",
                dst.display()
            ))));
        }
        fs::rename(&temp, dst)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

/// Writes the marker with `id` into `dir` atomically: under its temporary name (a stray one removed first), synced,
/// renamed into place only while `still` holds, and the directory synced.
fn write_marker(dir: &Path, id: &str, still: &dyn Fn() -> bool) -> Result<(), StoreError> {
    let temp = dir.join(MARKER_TEMP);
    match fs::remove_file(&temp) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    writeln!(file, "{id}")?;
    file.sync_all()?;
    drop(file);
    if !still() {
        let _ = fs::remove_file(&temp);
        return Err(refused(
            "the new image directory changed while the pictures were copied",
        ));
    }
    fs::rename(&temp, dir.join(MARKER))?;
    sync_dir(dir)
}

/// Syncs a directory's entries.
pub(crate) fn sync_dir(dir: &Path) -> Result<(), StoreError> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::store::Seam;
    use crate::{AnalysisStore, Image, ImageRoot};
    use std::fs;
    use tempfile::TempDir;

    const SEC: i64 = 1_000_000;
    const HOUR: i64 = 3_600 * SEC;

    fn stamp() -> crate::volume::LocationStamp {
        crate::volume::LocationStamp {
            name: ".stamp".to_owned(),
            tag: "tag".to_owned(),
        }
    }

    fn two_packs(db: &std::path::Path, old: &std::path::Path) -> AnalysisStore {
        let mut store = AnalysisStore::open(db, old).unwrap();
        for at in [10 * SEC, HOUR + 10 * SEC] {
            let image = Image {
                width: 64,
                height: 36,
                bytes: b"picture".to_vec(),
            };
            store
                .append_preview("front", at, image, "image/webp")
                .unwrap();
        }
        store
    }

    /// A move that stops after its first pack is copied (the process ends there) leaves no marker in the new directory,
    /// so the store opened there is not verified, and the old directory stays whole and verified; the next attempt,
    /// into the directory it claimed, copies everything again and finishes.
    #[test]
    fn a_move_stopped_part_way_leaves_the_old_copy_in_use() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("analysis.sqlite");
        let old = dir.path().join("analysis");
        let mut store = two_packs(&db, &old);
        let new = dir.path().join("images");
        store.stage_move(&new, None).unwrap();
        fs::write(new.join(".stamp"), b"tag").unwrap();
        store.seam = Some(Box::new(|seam, _| {
            if seam == Seam::Copied {
                panic!("the process stops");
            }
        }));
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            store.copy_images(&new, Some(&stamp()))
        }));
        assert!(stopped.is_err());
        drop(store);
        assert!(new.join("preview/front/1970-01-01/00.pack").is_file());
        assert!(!new.join(super::MARKER).exists());

        let root = ImageRoot::location(&new, ".stamp", "tag");
        let mut moved = AnalysisStore::open_images(&db, &root).unwrap();
        assert!(!moved.check_image_volume().unwrap());
        assert!(moved.images_unverified().unwrap());
        drop(moved);

        let mut store = AnalysisStore::open(&db, &old).unwrap();
        assert!(store.check_image_volume().unwrap());
        assert_eq!(store.survey_image_directory().unwrap().present, 2);
        store.stage_move(&new, None).unwrap();
        assert_eq!(store.copy_images(&new, Some(&stamp())).unwrap().packs, 2);
        drop(store);
        let mut moved = AnalysisStore::open_images(&db, &root).unwrap();
        assert!(moved.check_image_volume().unwrap());
        assert_eq!(moved.staged_move(&new).unwrap(), Some(old.clone()));
        assert_eq!(moved.remove_images_from(&old).unwrap().packs, 2);
        assert_eq!(moved.staged_move(&new).unwrap(), None);
        assert!(!old.join(super::MARKER).exists());
    }

    /// A cleanup stopped after its first deletion leaves the marker and the move record; run again, it deletes the rest
    /// and then both.
    #[test]
    fn a_cleanup_stopped_part_way_is_finished_by_running_it_again() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("analysis.sqlite");
        let old = dir.path().join("analysis");
        let mut store = two_packs(&db, &old);
        let new = dir.path().join("images");
        store.stage_move(&new, None).unwrap();
        fs::write(new.join(".stamp"), b"tag").unwrap();
        store.copy_images(&new, Some(&stamp())).unwrap();
        drop(store);
        let root = ImageRoot::location(&new, ".stamp", "tag");
        let mut moved = AnalysisStore::open_images(&db, &root).unwrap();
        moved.seam = Some(Box::new(|seam, _| {
            if seam == Seam::Removed {
                panic!("the process stops");
            }
        }));
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            moved.remove_images_from(&old)
        }));
        assert!(stopped.is_err());
        moved.seam = None;
        assert!(old.join(super::MARKER).is_file());
        assert_eq!(moved.staged_move(&new).unwrap(), Some(old.clone()));
        assert_eq!(moved.remove_images_from(&old).unwrap().packs, 1);
        assert!(!old.join(super::MARKER).exists());
        assert_eq!(moved.staged_move(&new).unwrap(), None);
    }
}
