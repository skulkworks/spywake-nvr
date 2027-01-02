//! Locks a clip for its link: AES-256-GCM in chunks, which browsers open by themselves.
//!
//! **A key locks one clip once.** The nonce is the file's number and the chunk's, so two different contents under one key
//! would give both away. That is why a [`Lock`] makes its own key, gives each file out once, and there is no way back from
//! a stored key to a `Lock`. What has to be made again gets a new one; what has to be *sent* again is sent from the file it
//! was locked into.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use serde::{Deserialize, Serialize};
use std::io::{self, Write};

const LABEL: &[u8; 20] = b"spywake shared clip\n";
/// A chunk before it is locked, and what locking adds to it.
pub(super) const CHUNK: usize = 1 << 20;
const TAG: usize = 16;
/// What is sent at once: 16 locked chunks.
pub(super) const PIECE: u64 = 16 * (CHUNK + TAG) as u64;

/// The files of a clip, by their numbers, in the order they are sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum File {
    About = 0,
    Play = 1,
    Original = 2,
}

impl File {
    pub fn name(self) -> &'static str {
        match self {
            File::About => "about",
            File::Play => "play",
            File::Original => "original",
        }
    }
}

/// How many pieces a locked file of this size is sent in.
pub(super) fn pieces(size: u64) -> u32 {
    size.div_ceil(PIECE) as u32
}

/// How many bytes so many take once they are locked.
pub(super) fn locked(plain: u64) -> u64 {
    plain + plain.div_ceil(CHUNK as u64) * TAG as u64
}

/// A new key, and which files it has locked. It has no `Debug`.
pub(super) struct Lock {
    bytes: [u8; 32],
    used: [bool; 3],
    chunk: usize,
}

impl Lock {
    pub fn new() -> io::Result<Self> {
        let mut bytes = [0; 32];
        crate::tls::provider()
            .secure_random
            .fill(&mut bytes)
            .map_err(|_| io::Error::other("no randomness for a key"))?;
        Ok(Self {
            bytes,
            used: [false; 3],
            chunk: CHUNK,
        })
    }

    /// Locks what is written into it, into `out`. Once for each file.
    pub fn file<W: Write>(&mut self, file: File, out: W) -> io::Result<Locker<W>> {
        if std::mem::replace(&mut self.used[file as usize], true) {
            return Err(io::Error::other("a key locks a file once"));
        }
        let key = UnboundKey::new(&AES_256_GCM, &self.bytes)
            .map_err(|_| io::Error::other("the key can't be used"))?;
        Ok(Locker {
            key: LessSafeKey::new(key),
            file,
            chunk: self.chunk,
            held: Vec::with_capacity(self.chunk + TAG),
            next: 0,
            plain: 0,
            locked: 0,
            out,
        })
    }

    /// The key as it is in the link. Nothing is locked with it any more.
    pub fn into_text(self) -> String {
        URL_SAFE_NO_PAD.encode(self.bytes)
    }
}

/// What a file took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Sizes {
    pub plain: u64,
    pub locked: u64,
}

/// One file being locked.
pub(super) struct Locker<W> {
    key: LessSafeKey,
    file: File,
    chunk: usize,
    /// The chunk being filled. A whole one is held until more comes, as the last one is locked differently.
    held: Vec<u8>,
    next: u64,
    plain: u64,
    locked: u64,
    out: W,
}

impl<W: Write> Locker<W> {
    fn seal(&mut self, last: bool) -> io::Result<()> {
        let mut nonce = [0; 12];
        nonce[..4].copy_from_slice(&(self.file as u32).to_be_bytes());
        nonce[4..].copy_from_slice(&self.next.to_be_bytes());
        // Before it is used, so that an error after it can't lead to a second use.
        self.next += 1;
        let mut with = [0; 21];
        with[..20].copy_from_slice(LABEL);
        with[20] = last.into();
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(with),
                &mut self.held,
            )
            .map_err(|_| io::Error::other("a part of the clip couldn't be locked"))?;
        self.out.write_all(&self.held)?;
        self.locked += self.held.len() as u64;
        self.held.clear();
        Ok(())
    }

    /// Locks what is left, and gives back where it was written to.
    pub fn finish(mut self) -> io::Result<(Sizes, W)> {
        if self.held.is_empty() {
            return Err(io::Error::other("there is nothing to lock"));
        }
        self.seal(true)?;
        self.out.flush()?;
        let sizes = Sizes {
            plain: self.plain,
            locked: self.locked,
        };
        Ok((sizes, self.out))
    }
}

impl<W: Write> Write for Locker<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.held.len() == self.chunk && !data.is_empty() {
            self.seal(false)?;
        }
        let n = data.len().min(self.chunk - self.held.len());
        self.held.extend_from_slice(&data[..n]);
        self.plain += n as u64;
        Ok(n)
    }

    /// A chunk is only written whole.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn locked(lock: &mut Lock, file: File, plain: &[u8], at_once: usize) -> (Sizes, Vec<u8>) {
        let mut locker = lock.file(file, Vec::new()).unwrap();
        for part in plain.chunks(at_once) {
            locker.write_all(part).unwrap();
        }
        locker.finish().unwrap()
    }

    #[test]
    fn a_clip_is_locked_as_the_shared_example() {
        let example: Value =
            serde_json::from_str(include_str!("../../../../shared-fixtures/shared-clip.json"))
                .unwrap();
        let bytes = |v: &Value| URL_SAFE_NO_PAD.decode(v.as_str().unwrap()).unwrap();
        let chunk = example["chunk_bytes"].as_u64().unwrap() as usize;
        for at_once in [1, 50, chunk, 1000] {
            let mut lock = Lock {
                bytes: bytes(&example["key"]).try_into().unwrap(),
                used: [false; 3],
                chunk,
            };
            for file in [File::About, File::Play, File::Original] {
                let made = &example["files"][file as usize];
                assert_eq!(made["name"], file.name());
                let plain = bytes(&made["plain"]);
                let (sizes, locked) = locked(&mut lock, file, &plain, at_once);
                assert!(
                    locked == bytes(&made["locked"]),
                    "{} written {at_once} at once",
                    file.name()
                );
                let expected = Sizes {
                    plain: plain.len() as u64,
                    locked: locked.len() as u64,
                };
                assert_eq!(sizes, expected);
            }
            assert_eq!(lock.into_text(), example["key"].as_str().unwrap());
        }
    }

    #[test]
    fn a_key_locks_each_file_once_and_a_new_clip_has_a_new_key() {
        let mut lock = Lock::new().unwrap();
        locked(&mut lock, File::Play, b"first", 10);
        assert!(lock.file(File::Play, Vec::new()).is_err());
        // An empty file has no last chunk.
        let empty = lock.file(File::Original, Vec::new()).unwrap();
        assert!(empty.finish().is_err());
        let key = lock.into_text();
        assert_eq!(key.len(), 43);
        assert_ne!(key, Lock::new().unwrap().into_text());
    }

    #[test]
    fn a_piece_is_sixteen_chunks() {
        assert_eq!(PIECE, 16_777_472);
        assert_eq!(
            [1, PIECE - 1, PIECE, PIECE + 1, 5 * PIECE].map(pieces),
            [1, 1, 1, 2, 5]
        );
    }
}
