//! The age v1 file format (<https://c2sp.org/age>) for one key of its post-quantum kind (`age1pq1…`). Files open with the
//! ordinary `age` program (1.3 or later) and with the page in `page/`. The server holds only a [`Recipient`], which locks
//! and can't open; the [`Identity`] is the owner's.
use hpke::{
    Deserializable, Kem, OpModeR, OpModeS, Serializable, aead::ChaCha20Poly1305, kdf::HkdfSha256,
    kem::XWing,
};
use ring::{aead, hkdf, hmac, rand::SecureRandom};

const INFO: &[u8] = b"age-encryption.org/mlkem768x25519";
type Private = <XWing as Kem>::PrivateKey;
type Public = <XWing as Kem>::PublicKey;
const CHUNK: usize = 64 * 1024;
const TAG: usize = 16;
/// What the owner's key starts with, in small letters.
const SECRET: &str = "age-secret-key-pq-";
/// How many of a key's last letters are typed again to show that it was kept.
pub const LAST: usize = 8;

/// Why something couldn't be locked or opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The text isn't a backup key, or a letter of it is wrong.
    #[error("this isn't a backup key, or a letter in it is wrong")]
    Key,
    /// The file was locked with another key.
    #[error("the file was locked with another key")]
    OtherKey,
    /// The file isn't a locked file, or it was changed or cut short.
    #[error("the file is damaged or cut short")]
    Damaged,
    /// The computer gave no randomness, or the cipher refused.
    #[error("the file couldn't be locked")]
    Lock,
}
type Result<T> = std::result::Result<T, Error>;

struct Len(usize);
impl hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}
fn derive(salt: &[u8], secret: &[u8], info: &[u8]) -> Result<[u8; 32]> {
    let mut out = [0; 32];
    hkdf::Salt::new(hkdf::HKDF_SHA256, salt)
        .extract(secret)
        .expand(&[info], Len(32))
        .and_then(|okm| okm.fill(&mut out))
        .map_err(|_| Error::Lock)?;
    Ok(out)
}
fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0; N];
    ring::rand::SystemRandom::new()
        .fill(&mut out)
        .map_err(|_| Error::Lock)?;
    Ok(out)
}
fn cipher(key: &[u8; 32]) -> Result<aead::LessSafeKey> {
    aead::UnboundKey::new(&aead::CHACHA20_POLY1305, key)
        .map(aead::LessSafeKey::new)
        .map_err(|_| Error::Lock)
}
fn nonce(n: u64, last: bool) -> aead::Nonce {
    let mut raw = [0; 12];
    raw[3..11].copy_from_slice(&n.to_be_bytes());
    raw[11] = last.into();
    aead::Nonce::assume_unique_for_key(raw)
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
/// Base64 without padding, as age writes it.
pub(crate) fn b64(data: &[u8]) -> String {
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = c.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - c.len()));
        for i in 0..=c.len() {
            out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}
pub(crate) fn unb64(text: &str) -> Result<Vec<u8>> {
    let (mut out, mut n, mut bits) = (vec![], 0u32, 0);
    for c in text.bytes() {
        let v = B64.iter().position(|b| *b == c).ok_or(Error::Damaged)? as u32;
        n = n << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
        }
    }
    Ok(out)
}

const BECH: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
fn polymod(values: impl Iterator<Item = u8>) -> u32 {
    let mut chk = 1u32;
    for v in values {
        let top = chk >> 25;
        chk = (chk & 0x1ff_ffff) << 5 ^ u32::from(v);
        for (i, g) in [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3]
            .iter()
            .enumerate()
        {
            if top >> i & 1 == 1 {
                chk ^= g;
            }
        }
    }
    chk
}
fn expand(hrp: &str) -> Vec<u8> {
    let b = hrp.as_bytes();
    b.iter()
        .map(|c| c >> 5)
        .chain([0])
        .chain(b.iter().map(|c| c & 31))
        .collect()
}
fn bech32(hrp: &str, data: &[u8]) -> String {
    let mut five: Vec<u8> = vec![];
    let (mut n, mut bits) = (0u32, 0);
    for b in data {
        n = n << 8 | u32::from(*b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            five.push((n >> bits & 31) as u8);
        }
    }
    if bits > 0 {
        five.push((n << (5 - bits) & 31) as u8);
    }
    let sum = polymod(
        expand(hrp)
            .into_iter()
            .chain(five.iter().copied())
            .chain([0; 6]),
    ) ^ 1;
    five.extend((0..6).map(|i| (sum >> (5 * (5 - i)) & 31) as u8));
    format!(
        "{hrp}1{}",
        five.iter()
            .map(|v| BECH[*v as usize] as char)
            .collect::<String>()
    )
}
/// Reads a key as typed: spaces and case don't matter, and a mistyped character is refused by the checksum.
fn unbech32(hrp: &str, text: &str) -> Result<Vec<u8>> {
    let text: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase();
    let body = text
        .strip_prefix(hrp)
        .and_then(|t| t.strip_prefix('1'))
        .ok_or(Error::Key)?;
    let five = body
        .bytes()
        .map(|c| {
            BECH.iter()
                .position(|b| *b == c)
                .map(|p| p as u8)
                .ok_or(Error::Key)
        })
        .collect::<Result<Vec<_>>>()?;
    if five.len() < 6 || polymod(expand(hrp).into_iter().chain(five.iter().copied())) != 1 {
        return Err(Error::Key);
    }
    let (mut out, mut n, mut bits) = (vec![], 0u32, 0);
    for v in &five[..five.len() - 6] {
        n = n << 5 | u32::from(*v);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
        }
    }
    Ok(out)
}

/// What the owner keeps: 32 random bytes, 77 characters as text. The server needs only [`Identity::recipient`].
pub struct Identity(Private);
impl Identity {
    /// A new key.
    pub fn new() -> Result<Self> {
        Self::of(&random::<32>()?)
    }
    fn of(seed: &[u8]) -> Result<Self> {
        Private::from_bytes(seed).map(Self).map_err(|_| Error::Key)
    }
    /// The key as somebody typed it: spaces and small or capital letters don't matter, a wrong letter is noticed.
    pub fn parse(text: &str) -> Result<Self> {
        Self::of(&unbech32(SECRET, text)?)
    }
    /// The key as text, for the owner's eyes only.
    pub fn text(&self) -> String {
        bech32(SECRET, &self.0.to_bytes()).to_uppercase()
    }
    /// The half that locks.
    pub fn recipient(&self) -> Recipient {
        Recipient(XWing::sk_to_pk(&self.0))
    }
    /// Opens a locked file.
    pub fn open(&self, file: &[u8]) -> Result<Vec<u8>> {
        let bad = || Error::Damaged;
        let end = file
            .windows(5)
            .take(4096)
            .position(|w| w == b"\n--- ")
            .ok_or_else(bad)?
            + 4;
        let line_end = end
            + file[end..]
                .iter()
                .position(|b| *b == b'\n')
                .ok_or_else(bad)?;
        let header = std::str::from_utf8(&file[..end]).map_err(|_| Error::Damaged)?;
        let mut lines = header.lines();
        if lines.next() != Some("age-encryption.org/v1") {
            return Err(Error::Damaged);
        }
        let share = lines
            .next()
            .and_then(|l| l.strip_prefix("-> mlkem768x25519 "))
            .ok_or(Error::OtherKey)?;
        let share =
            <XWing as Kem>::EncappedKey::from_bytes(&unb64(share)?).map_err(|_| Error::Damaged)?;
        let key = unb64(lines.next().ok_or_else(bad)?)?;
        if key.len() != 32 {
            return Err(Error::Damaged);
        }
        let file_key = hpke::single_shot_open::<ChaCha20Poly1305, HkdfSha256, XWing>(
            &OpModeR::Base,
            &self.0,
            &share,
            INFO,
            &key,
            b"",
        )
        .map_err(|_| Error::OtherKey)?;
        let mac = hmac::Key::new(hmac::HMAC_SHA256, &derive(&[], &file_key, b"header")?);
        let given = std::str::from_utf8(&file[end + 1..line_end]).map_err(|_| Error::Damaged)?;
        hmac::verify(&mac, &file[..end], &unb64(given)?).map_err(|_| Error::Damaged)?;
        let body = &file[line_end + 1..];
        if body.len() < 16 + TAG {
            return Err(Error::Damaged);
        }
        let payload = cipher(&derive(&body[..16], &file_key, b"payload")?)?;
        let count = (body.len() - 16).div_ceil(CHUNK + TAG);
        let mut out = Vec::with_capacity(body.len());
        for (i, c) in body[16..].chunks(CHUNK + TAG).enumerate() {
            let mut c = c.to_vec();
            let plain = payload
                .open_in_place(nonce(i as u64, i + 1 == count), aead::Aad::empty(), &mut c)
                .map_err(|_| Error::Damaged)?;
            out.extend_from_slice(plain);
        }
        Ok(out)
    }
}

/// Whether `typed` is the end of the key `text`, whatever its spaces and capitals.
pub fn ends_with(text: &str, typed: &str) -> bool {
    let typed: String = typed.chars().filter(|c| !c.is_whitespace()).collect();
    typed.len() == LAST && text.to_uppercase().ends_with(&typed.to_uppercase())
}

/// The half the server keeps: it can lock files and never open them.
#[derive(Clone)]
pub struct Recipient(Public);
impl Recipient {
    /// It as text (`age1pq1…`, 1,959 characters).
    pub fn text(&self) -> String {
        bech32("age1pq", &self.0.to_bytes())
    }
    /// It from its text.
    pub fn parse(text: &str) -> Result<Self> {
        Public::from_bytes(&unbech32("age1pq", text)?)
            .map(Self)
            .map_err(|_| Error::Key)
    }
    /// Locks a file.
    pub fn seal(&self, plain: &[u8]) -> Result<Vec<u8>> {
        let file_key = random::<16>()?;
        let (share, key) = hpke::single_shot_seal::<ChaCha20Poly1305, HkdfSha256, XWing>(
            &OpModeS::Base,
            &self.0,
            INFO,
            &file_key,
            b"",
        )
        .map_err(|_| Error::Lock)?;
        let header = format!(
            "age-encryption.org/v1\n-> mlkem768x25519 {}\n{}\n---",
            b64(&share.to_bytes()),
            b64(&key)
        );
        let mac = hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA256, &derive(&[], &file_key, b"header")?),
            header.as_bytes(),
        );
        let count = plain.len().div_ceil(CHUNK).max(1);
        let mut out = Vec::with_capacity(plain.len() + 2048 + count * TAG);
        out.extend_from_slice(format!("{header} {}\n", b64(mac.as_ref())).as_bytes());
        let salt = random::<16>()?;
        out.extend_from_slice(&salt);
        let payload = cipher(&derive(&salt, &file_key, b"payload")?)?;
        for i in 0..count {
            let from = out.len();
            out.extend_from_slice(&plain[i * CHUNK..plain.len().min((i + 1) * CHUNK)]);
            let tag = payload
                .seal_in_place_separate_tag(
                    nonce(i as u64, i + 1 == count),
                    aead::Aad::empty(),
                    &mut out[from..],
                )
                .map_err(|_| Error::Lock)?;
            out.extend_from_slice(tag.as_ref());
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locked_file_opens_with_its_key_only_and_whole_only() {
        let key = Identity::new().unwrap();
        let held = Identity::parse(&key.text()).unwrap();
        let half = Recipient::parse(&key.recipient().text()).unwrap();
        for n in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 3 * CHUNK] {
            let plain: Vec<u8> = (0..n).map(|i| i as u8).collect();
            let mut sealed = half.seal(&plain).unwrap();
            assert_eq!(held.open(&sealed).unwrap(), plain, "{n}");
            assert_eq!(Identity::new().unwrap().open(&sealed), Err(Error::OtherKey));
            let last = sealed.len() - 1;
            assert_eq!(held.open(&sealed[..last]), Err(Error::Damaged));
            sealed[last] ^= 1;
            assert_eq!(held.open(&sealed), Err(Error::Damaged));
        }
        // A whole chunk cut off the end is noticed too.
        let long = half.seal(&vec![7; 2 * CHUNK]).unwrap();
        assert!(held.open(&long[..long.len() - CHUNK - TAG]).is_err());
    }

    #[test]
    fn a_key_is_read_as_people_type_it_and_a_wrong_letter_is_noticed() {
        let text = Identity::new().unwrap().text();
        assert_eq!(text.len(), 77);
        let typed: String = text
            .to_lowercase()
            .as_bytes()
            .chunks(4)
            .map(|c| format!("{} ", String::from_utf8_lossy(c)))
            .collect();
        assert_eq!(Identity::parse(&typed).unwrap().text(), text);
        for at in [20, 45, 76] {
            let mut wrong = text.clone().into_bytes();
            wrong[at] = if wrong[at] == b'Q' { b'P' } else { b'Q' };
            let wrong = String::from_utf8(wrong).unwrap();
            assert!(Identity::parse(&wrong).is_err());
        }
        assert!(Identity::parse("").is_err() && Identity::parse(&text[..70]).is_err());
        let end = text[69..].to_lowercase();
        assert!(ends_with(&text, &format!("{} {}", &end[..4], &end[4..])));
        assert!(!ends_with(&text, &end[1..]) && !ends_with(&text, ""));
    }
}
